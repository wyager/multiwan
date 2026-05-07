use std::net::IpAddr;
use std::num::NonZeroU32;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use rand::random;
use surge_ping::{Client, Config, ICMP, PingIdentifier, PingSequence};
use tracing::{debug, warn};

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

    fn ensure_client(&mut self) -> Result<Client> {
        let idx = match self.index {
            Some(i) => i,
            None => {
                let i = iface_index(&self.name)?;
                self.index = Some(i);
                i
            }
        };
        if self.client.is_none() {
            let config = Config::builder()
                .kind(ICMP::V4)
                .interface_index(idx)
                .build();
            let client = Client::new(&config)
                .with_context(|| format!("create ICMP socket bound to {}", self.name))?;
            self.client = Some(client);
        }
        Ok(self.client.as_ref().unwrap().clone())
    }

    /// Ping all hosts in parallel. Period succeeds if any one host replies.
    pub async fn probe(&mut self, hosts: &[IpAddr], timeout: Duration) -> bool {
        let client = match self.ensure_client() {
            Ok(c) => c,
            Err(e) => {
                debug!(iface = %self.name, error = %e, "client init failed; treating period as fail");
                // Drop both so the next period re-resolves index and rebuilds
                // the socket (handles iface coming up after daemon start).
                self.client = None;
                self.index = None;
                return false;
            }
        };
        let ident = PingIdentifier(random());
        let mut tasks = Vec::with_capacity(hosts.len());
        for (i, host) in hosts.iter().enumerate() {
            let client = client.clone();
            let host = *host;
            let iface = self.name.clone();
            tasks.push(tokio::spawn(async move {
                let mut pinger = client.pinger(host, ident).await;
                pinger.timeout(timeout);
                let res = pinger.ping(PingSequence(i as u16), &[0u8; 32]).await;
                match res {
                    Ok((_, rtt)) => {
                        debug!(iface = %iface, %host, ?rtt, "ping ok");
                        true
                    }
                    Err(e) => {
                        debug!(iface = %iface, %host, error = ?e, "ping fail");
                        false
                    }
                }
            }));
        }
        let mut any_ok = false;
        for t in tasks {
            match t.await {
                Ok(true) => any_ok = true,
                Ok(false) => {}
                Err(e) => warn!(iface = %self.name, error = %e, "ping task panicked"),
            }
        }
        any_ok
    }
}
