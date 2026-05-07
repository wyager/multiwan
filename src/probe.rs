use std::net::IpAddr;
use std::num::NonZeroU32;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures::future::join_all;
use rand::random;
use socket2::Type;
use surge_ping::{Client, Config, ICMP, PingIdentifier, PingSequence};
use tracing::debug;

/// Look up an interface's index by name. Returns Err if no such interface
/// or if the OS reported index 0 (only happens on broken/unsupported setups).
pub fn iface_index(name: &str) -> Result<NonZeroU32> {
    let ifs = if_addrs::get_if_addrs().context("get_if_addrs")?;
    for i in ifs {
        if i.name == name
            && let Some(idx) = i.index
            && let Some(nz) = NonZeroU32::new(idx)
        {
            return Ok(nz);
        }
    }
    Err(anyhow!("interface {name} not found"))
}

pub struct IfacePinger {
    name: String,
    /// Resolved lazily so the daemon can start before the iface exists
    /// (e.g. PPPoE not yet up) and recover if it disappears.
    index: Option<NonZeroU32>,
    /// Owned, never cloned. surge-ping's Client::Drop unconditionally calls
    /// reply_map.mark_destroyed(), so dropping any clone breaks the original.
    client: Option<Client>,
}

impl IfacePinger {
    pub fn new(name: String) -> Self {
        Self {
            name,
            index: None,
            client: None,
        }
    }

    fn ensure_client(&mut self) -> Result<&Client> {
        let idx = match self.index {
            Some(i) => i,
            None => {
                let i = iface_index(&self.name)?;
                self.index = Some(i);
                i
            }
        };
        if self.client.is_none() {
            // SOCK_RAW so IP_BOUND_IF is honored on macOS/FreeBSD; we already
            // require root to open ICMP raw sockets, so RAW is the right
            // default. surge-ping falls back to DGRAM if RAW open fails.
            let config = Config::builder()
                .kind(ICMP::V4)
                .sock_type_hint(Type::RAW)
                .interface_index(idx)
                .build();
            let client = Client::new(&config)
                .with_context(|| format!("create ICMP socket bound to {}", self.name))?;
            self.client = Some(client);
        }
        Ok(self.client.as_ref().unwrap())
    }

    /// Ping all hosts in parallel. Period succeeds if any one host replies.
    pub async fn probe(&mut self, hosts: &[IpAddr], timeout: Duration) -> bool {
        // Build the per-host pingers up front, scoped so the &Client borrow
        // ends before we await the actual ping futures.
        let pingers: Vec<surge_ping::Pinger> = {
            let client = match self.ensure_client() {
                Ok(c) => c,
                Err(e) => {
                    debug!(iface = %self.name, error = %e, "client init failed");
                    self.client = None;
                    self.index = None;
                    return false;
                }
            };
            let ident = PingIdentifier(random());
            let mut pingers = Vec::with_capacity(hosts.len());
            for host in hosts {
                pingers.push(client.pinger(*host, ident).await);
            }
            pingers
        };

        let futs = pingers.into_iter().enumerate().map(|(i, mut p)| async move {
            p.timeout(timeout);
            p.ping(PingSequence(i as u16), &[0u8; 32]).await
        });
        let results = join_all(futs).await;

        let mut any_ok = false;
        for (host, res) in hosts.iter().zip(results.into_iter()) {
            match res {
                Ok((_, rtt)) => {
                    any_ok = true;
                    debug!(iface = %self.name, %host, ?rtt, "ping ok");
                }
                Err(e) => debug!(iface = %self.name, %host, error = ?e, "ping fail"),
            }
        }
        any_ok
    }
}
