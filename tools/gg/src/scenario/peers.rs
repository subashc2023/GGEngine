//! One peer already compares both worlds on the same settled tick. Read its results.

use gg_api::{ComparedTicks, Failure, PeerComparison};
use serde_json::{Value, json};

use super::{Live, Verdict};

struct Window {
    run: u64,
    epoch: u64,
    ticks: ComparedTicks,
}

impl Window {
    fn evidence(&self) -> Value {
        json!({"run":self.run, "epoch":self.epoch, "first":self.ticks.first, "last":self.ticks.last})
    }

    /// A resync can finish between polls. Its mismatch still belongs to the old epoch.
    fn result(&self, peers: &PeerComparison) -> Option<Verdict> {
        let ComparedTicks { first, last } = self.ticks;
        if let Some(mismatch) = &peers.mismatch
            && mismatch.epoch == self.epoch
            && mismatch.first <= first
            && (first..=last).contains(&mismatch.tick)
        {
            let field = if mismatch.host.content != mismatch.joiner.content {
                "content"
            } else {
                "layout"
            };
            let mut evidence = self.evidence();
            evidence["reason"] = json!("net.desync");
            evidence["field"] = json!(field);
            evidence["mismatch"] = json!(mismatch);
            return Some(Verdict::Failed(evidence));
        }
        let reason = if !peers.connected {
            "disconnected"
        } else if peers.epoch != self.epoch {
            "comparison_interrupted"
        } else if let Some(matched) = peers.matched
            && matched.first > first
        {
            "gap"
        } else if peers.matched.is_some_and(|matched| matched.last >= last) {
            return Some(Verdict::Ready(self.evidence()));
        } else {
            return None;
        };
        let mut evidence = self.evidence();
        evidence["reason"] = json!(reason);
        evidence["current"] = json!(peers);
        Some(Verdict::Incomplete(evidence))
    }
}

pub(super) fn check(live: &mut Live<'_>, ticks: u64) -> Result<Verdict, Failure> {
    let mut window: Option<Window> = None;
    loop {
        let status = live.status()?;
        if live.scene.is_some() && live.scene != status.scene.as_deref() {
            return Ok(Verdict::Failed(json!({
                "field":"scene", "expected":live.scene, "actual":status.scene
            })));
        }
        let (Some(observation), Some(peers)) = (status.observation, status.peers) else {
            return Ok(Verdict::Incomplete(json!({"reason":"no_comparison"})));
        };
        let run = observation.run;
        let window = match &mut window {
            Some(window) => window,
            None => {
                let first = status.ticks;
                let Some(last) = first.checked_add(ticks - 1) else {
                    return Ok(Verdict::Incomplete(json!({"reason":"tick_overflow"})));
                };
                window.insert(Window {
                    run,
                    epoch: peers.epoch,
                    ticks: ComparedTicks { first, last },
                })
            }
        };
        if window.run != run {
            return Ok(Verdict::Incomplete(json!({"reason":"run_changed"})));
        }
        if let Some(result) = window.result(&peers) {
            return Ok(result);
        }
        if status.paused || !live.pause() {
            let reason = if status.paused { "paused" } else { "deadline" };
            let mut evidence = window.evidence();
            evidence["reason"] = json!(reason);
            evidence["matched"] = json!(peers.matched);
            return Ok(Verdict::Incomplete(evidence));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_requested_epoch_and_all_its_ticks_count() {
        let window = Window {
            run: 2,
            epoch: 5,
            ticks: ComparedTicks {
                first: 10,
                last: 12,
            },
        };
        let mut peers = PeerComparison {
            connected: true,
            epoch: 5,
            matched: Some(ComparedTicks { first: 6, last: 11 }),
            mismatch: None,
        };
        assert!(window.result(&peers).is_none());
        peers.matched = Some(ComparedTicks { first: 6, last: 12 });
        assert!(matches!(window.result(&peers), Some(Verdict::Ready(_))));
        peers.matched = Some(ComparedTicks {
            first: 11,
            last: 13,
        });
        assert!(matches!(
            window.result(&peers),
            Some(Verdict::Incomplete(_))
        ));
        peers.epoch = 6;
        peers.matched = Some(ComparedTicks {
            first: 10,
            last: 14,
        });
        assert!(matches!(
            window.result(&peers),
            Some(Verdict::Incomplete(_))
        ));
        let hash = |n| gg_api::Hash {
            content: format!("{n:016x}"),
            layout: "0".repeat(16),
        };
        peers.mismatch = Some(gg_api::PeerMismatch {
            epoch: 5,
            first: 6,
            tick: 11,
            host: hash(1),
            joiner: hash(2),
        });
        let Some(Verdict::Failed(details)) = window.result(&peers) else {
            panic!("the mismatch survives a resync");
        };
        assert_eq!(details["field"], "content");
        assert_eq!(details["mismatch"]["tick"], 11);
    }
}
