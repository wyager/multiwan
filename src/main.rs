mod cli;
mod exec;
mod probe;
mod state;

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use futures::future::join_all;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{info, warn};

use crate::cli::{Cli, IfaceSpec};
use crate::probe::IfacePinger;
use crate::state::{Health, IfaceState, Thresholds, Transition};

struct IfaceRuntime {
    spec: IfaceSpec,
    pinger: IfacePinger,
    state: IfaceState,
}

struct Daemon {
    ifaces: Vec<IfaceRuntime>,
    /// Indices into `ifaces`, sorted by priority ascending (best first).
    /// Stable for the daemon's lifetime since priorities don't change.
    priority_order: Vec<usize>,
    /// Index into `ifaces` of the currently-active interface, or None if
    /// nothing has been activated yet.
    active: Option<usize>,
    test_hosts: Vec<std::net::IpAddr>,
    period: Duration,
    ping_timeout: Duration,
    thresholds: Thresholds,
}

impl Daemon {
    fn new(cli: Cli) -> Self {
        let ifaces: Vec<IfaceRuntime> = cli
            .interfaces
            .into_iter()
            .map(|spec| IfaceRuntime {
                pinger: IfacePinger::new(spec.name.clone()),
                state: IfaceState::default(),
                spec,
            })
            .collect();
        let mut priority_order: Vec<usize> = (0..ifaces.len()).collect();
        priority_order.sort_by_key(|&i| ifaces[i].spec.priority);
        Daemon {
            ifaces,
            priority_order,
            active: None,
            test_hosts: cli.test_hosts,
            period: cli.period,
            ping_timeout: cli.ping_timeout,
            thresholds: Thresholds {
                fail_count: cli.fail_count,
                recover_count: cli.recover_count,
                failover_count: cli.failover_count,
            },
        }
    }

    /// Run one probe round across all interfaces in parallel and feed each
    /// result into its state machine. Returns whether any transition fired
    /// that should trigger a failover check.
    async fn tick(&mut self) -> bool {
        let hosts = self.test_hosts.clone();
        let timeout = self.ping_timeout;

        // Take pingers out so we can probe concurrently without aliasing
        // self.ifaces. We'll write them back below.
        let mut pingers: Vec<IfacePinger> = self
            .ifaces
            .iter_mut()
            .map(|r| std::mem::replace(&mut r.pinger, IfacePinger::new(String::new())))
            .collect();

        let probe_futs = pingers.iter_mut().map(|p| {
            let hosts = hosts.clone();
            async move { p.probe(&hosts, timeout).await }
        });
        let results = join_all(probe_futs).await;

        for (rt, p) in self.ifaces.iter_mut().zip(pingers.into_iter()) {
            rt.pinger = p;
        }

        let mut should_check = false;
        for (rt, success) in self.ifaces.iter_mut().zip(results.into_iter()) {
            let prev = rt.state.health();
            let trans = rt.state.observe(success, self.thresholds);
            if !matches!(trans, Transition::None) {
                info!(
                    iface = %rt.spec.name,
                    from = %prev,
                    to = %rt.state.health(),
                    success,
                    "state transition"
                );
            }
            if trans.triggers_failover_check() {
                should_check = true;
            }
        }
        should_check
    }

    /// Pick the highest-priority interface currently in GOOD state.
    fn best_good(&self) -> Option<usize> {
        self.priority_order
            .iter()
            .copied()
            .find(|&i| self.ifaces[i].state.health() == Health::Good)
    }

    async fn failover_check(&mut self) {
        let Some(best) = self.best_good() else {
            info!("failover check: no GOOD interface available; not switching");
            return;
        };
        if self.active == Some(best) {
            return;
        }
        let prev_active = self.active;
        let mut deactivated_prev = false;
        if let Some(prev_idx) = prev_active {
            let prev = &self.ifaces[prev_idx];
            if let Some(deactivate) = prev.spec.deactivate.clone() {
                let name = prev.spec.name.clone();
                if let Err(e) = exec::run_script(&name, "deactivate", &deactivate).await {
                    warn!(iface = %name, error = %e, "deactivate failed; continuing with activation anyway");
                }
                deactivated_prev = true;
            }
        }
        let new = &self.ifaces[best];
        let name = new.spec.name.clone();
        let activate = new.spec.activate.clone();
        info!(
            from = ?prev_active.map(|i| self.ifaces[i].spec.name.as_str()),
            to = %name,
            "failover: activating new interface"
        );
        if let Err(e) = exec::run_script(&name, "activate", &activate).await {
            warn!(iface = %name, error = %e, "activate failed");
            // If we already tore down the previous active interface, neither
            // is now active. Otherwise the previous one is presumably still
            // active (we never touched it).
            if deactivated_prev {
                self.active = None;
            }
            return;
        }
        self.active = Some(best);
    }

    async fn run(mut self) -> Result<()> {
        info!(
            period = ?self.period,
            ping_timeout = ?self.ping_timeout,
            interfaces = self.ifaces.len(),
            test_hosts = self.test_hosts.len(),
            "starting WAN failover daemon"
        );
        for rt in &self.ifaces {
            info!(
                iface = %rt.spec.name,
                priority = rt.spec.priority,
                activate = %rt.spec.activate.display(),
                deactivate = ?rt.spec.deactivate.as_ref().map(|p| p.display().to_string()),
                "configured interface"
            );
        }

        let mut sigterm =
            signal(SignalKind::terminate()).context("install SIGTERM handler")?;
        let mut sigint = signal(SignalKind::interrupt()).context("install SIGINT handler")?;

        let mut next_tick = Instant::now() + self.period;
        loop {
            tokio::select! {
                _ = sigterm.recv() => { info!("SIGTERM received, exiting"); return Ok(()); }
                _ = sigint.recv() => { info!("SIGINT received, exiting"); return Ok(()); }
                _ = tokio::time::sleep_until(next_tick.into()) => {}
            }
            // Schedule next tick from the intended time (not from now) so a
            // long probe round doesn't drift the cadence.
            next_tick += self.period;
            let now = Instant::now();
            if next_tick < now {
                warn!(
                    behind = ?(now - next_tick),
                    "probe round overran period; resyncing tick schedule"
                );
                next_tick = now + self.period;
            }

            let should_check = self.tick().await;
            if should_check {
                self.failover_check().await;
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    cli.validate()?;

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    Daemon::new(cli).run().await
}
