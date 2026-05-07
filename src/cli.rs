use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, anyhow};
use clap::Parser;

#[derive(Debug, Clone)]
pub struct IfaceSpec {
    pub name: String,
    /// Lower number = higher priority.
    pub priority: u32,
    pub activate: PathBuf,
    pub deactivate: Option<PathBuf>,
}

impl FromStr for IfaceSpec {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = s.split(':').collect();
        let (name, prio, activate, deactivate) = match parts.as_slice() {
            [n, p, a] => (*n, *p, *a, None),
            [n, p, a, d] => (*n, *p, *a, Some(*d)),
            _ => {
                return Err(anyhow!(
                    "--if expects name:priority:activate[:deactivate], got {s:?}"
                ));
            }
        };
        if name.is_empty() {
            return Err(anyhow!("interface name must not be empty"));
        }
        let priority: u32 = prio
            .parse()
            .with_context(|| format!("invalid priority {prio:?}"))?;
        Ok(IfaceSpec {
            name: name.to_string(),
            priority,
            activate: PathBuf::from(activate),
            deactivate: deactivate.map(PathBuf::from),
        })
    }
}

fn parse_secs(s: &str) -> Result<Duration, String> {
    let secs: f64 = s.parse().map_err(|e: std::num::ParseFloatError| e.to_string())?;
    if !secs.is_finite() || secs <= 0.0 {
        return Err("must be a positive finite number of seconds".into());
    }
    Ok(Duration::from_secs_f64(secs))
}

fn default_test_hosts() -> Vec<IpAddr> {
    vec![
        IpAddr::from([1, 1, 1, 1]),
        IpAddr::from([8, 8, 8, 8]),
        IpAddr::from([9, 9, 9, 9]),
    ]
}

#[derive(Parser, Debug)]
#[command(version, about = "WAN failover daemon (FreeBSD/macOS/Linux)")]
pub struct Cli {
    /// Interface spec: name:priority:activate[:deactivate]. Repeatable.
    #[arg(long = "if", required = true, value_name = "SPEC")]
    pub interfaces: Vec<IfaceSpec>,

    /// Probe period, seconds.
    #[arg(long, default_value = "3", value_parser = parse_secs)]
    pub period: Duration,

    /// Per-ping timeout, seconds. Should be < period.
    #[arg(long = "ping-timeout", default_value = "1", value_parser = parse_secs)]
    pub ping_timeout: Duration,

    /// Test hosts to ping. Defaults to 1.1.1.1, 8.8.8.8, 9.9.9.9.
    #[arg(long = "test-host", default_values_t = default_test_hosts())]
    pub test_hosts: Vec<IpAddr>,

    /// Consecutive failed periods needed for GOOD -> SKETCHY.
    #[arg(long, default_value_t = 3)]
    pub fail_count: u32,

    /// Consecutive successful periods needed for BAD -> SKETCHY.
    #[arg(long, default_value_t = 3)]
    pub recover_count: u32,

    /// Same-direction periods inside SKETCHY needed to commit GOOD or BAD
    /// (and trigger a failover check).
    #[arg(long, default_value_t = 3)]
    pub failover_count: u32,
}

impl Cli {
    /// Validate semantic invariants beyond what clap can enforce.
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.ping_timeout >= self.period {
            return Err(anyhow!(
                "--ping-timeout ({:?}) must be less than --period ({:?})",
                self.ping_timeout,
                self.period
            ));
        }
        if self.test_hosts.is_empty() {
            return Err(anyhow!("at least one --test-host is required"));
        }
        for ip in &self.test_hosts {
            if !ip.is_ipv4() {
                return Err(anyhow!("only IPv4 test hosts are supported (got {ip})"));
            }
        }
        let mut names: Vec<&str> = self.interfaces.iter().map(|i| i.name.as_str()).collect();
        names.sort_unstable();
        if names.windows(2).any(|w| w[0] == w[1]) {
            return Err(anyhow!("--if names must be unique"));
        }
        let mut prios: Vec<u32> = self.interfaces.iter().map(|i| i.priority).collect();
        prios.sort_unstable();
        if prios.windows(2).any(|w| w[0] == w[1]) {
            return Err(anyhow!("--if priorities must be unique"));
        }
        for spec in &self.interfaces {
            if !spec.activate.exists() {
                return Err(anyhow!(
                    "activate script for {} not found: {}",
                    spec.name,
                    spec.activate.display()
                ));
            }
            if let Some(d) = &spec.deactivate
                && !d.exists()
            {
                return Err(anyhow!(
                    "deactivate script for {} not found: {}",
                    spec.name,
                    d.display()
                ));
            }
        }
        Ok(())
    }
}
