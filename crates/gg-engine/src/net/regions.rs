//! Select a TLS relay once, before a command-line session prints its code.

use std::io;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use gg_core::{Error, Result};
use tracing::info;

use crate::args::Net;
use crate::codes;

/// Each candidate costs a worker and one anonymous TLS connection, once per run.
const LIMIT: usize = 8;
const WITHIN: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq)]
pub(crate) struct Region {
    tag: String,
    address: String,
}

/// Regional hosts choose at startup. A guest follows the tag in the code, even if another
/// region is closer. Only the host's relay has the room.
#[derive(Debug, PartialEq)]
pub(crate) enum Routing {
    Choose(Vec<Region>),
    Follow(String),
}

fn valid(tag: &str) -> bool {
    (1..=3).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_alphabetic())
}

pub(crate) fn split_code(text: &str) -> std::result::Result<(Option<String>, &str), &'static str> {
    let Some((tag, code)) = text.trim().split_once(':') else {
        return Ok((None, text));
    };
    if !valid(tag) {
        return Err("expected a region of one to three letters before the code");
    }
    Ok((Some(tag.to_ascii_uppercase()), code))
}

/// Normalize the host and port so alternate spellings don't trigger duplicate probes.
fn endpoint(address: &str) -> Option<String> {
    if !crate::args::invitation_relay(address) {
        return None;
    }
    let (host, port) = address.strip_prefix("tls://")?.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let host = if let Some(ip) = host.strip_prefix('[') {
        let ip: std::net::Ipv6Addr = ip.strip_suffix(']')?.parse().ok()?;
        format!("[{ip}]")
    } else {
        host.to_ascii_lowercase()
    };
    Some(format!("tls://{host}:{port}"))
}

impl Region {
    pub(crate) fn parse(list: &str) -> std::result::Result<Vec<Self>, &'static str> {
        let mut regions: Vec<Self> = Vec::new();
        for item in list.split(',') {
            let Some((tag, address)) = item.split_once('=') else {
                return Err("use `--relays EU=tls://host:port,NA=tls://host:port`");
            };
            if regions.len() == LIMIT {
                return Err("`--relays` takes at most eight regions");
            }
            let Some(address) = endpoint(address).filter(|_| valid(tag)) else {
                return Err(
                    "`--relays` needs one to three letters and a TLS relay for each region",
                );
            };
            if regions
                .iter()
                .any(|r| tag.eq_ignore_ascii_case(&r.tag) || address == r.address)
            {
                return Err("`--relays` needs distinct regions and relay addresses");
            }
            regions.push(Self {
                tag: tag.to_ascii_uppercase(),
                address,
            });
        }
        Ok(regions)
    }

    pub(crate) fn follow(regions: Vec<Self>, tag: &str) -> Option<String> {
        regions
            .into_iter()
            .find(|r| r.tag == tag)
            .map(|r| r.address)
    }
}

impl Routing {
    /// Resolve once before printing anything. The normal single-relay path then pins leases,
    /// ticket pickups and reconnects to that relay for the lifetime of the session.
    pub(crate) fn select(&self, net: &mut Net) -> Result<&str> {
        match self {
            Self::Follow(tag) => Ok(tag),
            Self::Choose(regions) => {
                let (Net::Host(at) | Net::Serve(at)) = net else {
                    unreachable!("only hosts choose a relay")
                };
                let winner = fastest(regions, WITHIN, |address, until| {
                    gg_relay::Endpoint::new(address)?.probe(until)
                })?;
                at.relay = Some(winner.address.clone().into());
                Ok(&winner.tag)
            }
        }
    }
}

/// DNS can outlive the timeout. Don't join the workers. They hold no session data, and
/// the command line can start only one session. Break equal times by configured order.
fn fastest(
    regions: &[Region],
    within: Duration,
    probe: impl Fn(&str, Instant) -> io::Result<Duration> + Copy + Send + 'static,
) -> Result<&Region> {
    let (send, receive) = mpsc::channel();
    let until = Instant::now() + within;
    for (index, region) in regions.iter().enumerate() {
        let send = send.clone();
        let address = region.address.clone();
        let worker = thread::Builder::new()
            .name(format!("gg-relay-{}", region.tag))
            .spawn(move || {
                let result = probe(&address, until);
                if Instant::now() < until {
                    drop(send.send((index, result)));
                }
            });
        if let Err(error) = worker {
            info!(region = %region.tag, %error, "Could not start a relay probe");
        }
    }
    drop(send);
    let mut best = None;
    while let Ok((index, result)) =
        receive.recv_timeout(until.saturating_duration_since(Instant::now()))
    {
        let tag = &regions[index].tag;
        match result {
            Ok(time) => {
                info!(region = %tag, setup_ms = time.as_secs_f64() * 1000.0, "Timed a relay's TCP and TLS connection");
                if best.is_none_or(|old| (time, index) < old) {
                    best = Some((time, index));
                }
            }
            Err(error) => info!(region = %tag, %error, "Skipped an unavailable relay"),
        }
    }
    let Some((_, index)) = best else {
        return Err(Error::new(
            codes::NET_RELAY,
            "no configured region answered with a verified TLS connection in time",
        ));
    };
    let selected = &regions[index];
    info!(region = %selected.tag, relay = %selected.address, "Selected the host's fastest relay");
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fastest_verified_region_wins_and_configuration_order_breaks_ties() {
        let regions =
            Region::parse("X=tls://down:1,A=tls://far:1,B=tls://near:1,C=tls://tie:1").unwrap();
        let selected = fastest(&regions, WITHIN, |address, _| match address {
            "tls://down:1" => Err(io::ErrorKind::InvalidData.into()),
            "tls://far:1" => Ok(Duration::from_millis(200)),
            _ => Ok(Duration::from_millis(15)),
        })
        .unwrap();
        assert_eq!(selected.tag, "B");
        let refused = fastest(&regions, WITHIN, |_, _| {
            Err(io::ErrorKind::ConnectionRefused.into())
        });
        assert_eq!(refused.unwrap_err().code(), "net.relay");
        assert!(fastest(&regions, Duration::ZERO, |_, _| Ok(Duration::ZERO)).is_err());
    }
}
