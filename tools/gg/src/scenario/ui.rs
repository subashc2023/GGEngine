//! A paused play check uses the game's own input and reads the resulting UI by name.

use gg_api::{Failure, Pressed, UiEventKind, UiList, WorldKind};
use serde_json::{Value, json};

use super::{Live, Step, Verdict};
use crate::game;

pub(super) fn check(live: &mut Live<'_>, step: &Step) -> Result<Verdict, Failure> {
    let start = live.status()?;
    let Some(now) = start.observation else {
        return Ok(Verdict::Incomplete(json!({"reason":"no_observation"})));
    };
    if !start.paused || !now.guarded || now.world != WorldKind::Play {
        return Ok(Verdict::Incomplete(
            json!({"reason":"needs_paused_local_play","ticks":start.ticks}),
        ));
    }
    if live.scene.is_some() && now.scene.as_deref() != live.scene {
        return Ok(Verdict::Failed(
            json!({"field":"scene","expected":live.scene,"actual":now.scene}),
        ));
    }
    if let Some((revision, ticks)) = &live.cursor
        && (*revision != now.revision || *ticks != now.ticks)
    {
        return Ok(Verdict::Superseded(
            json!({"reason":"play_changed","expected_revision":revision,"revision":now.revision,"expected_tick":ticks,"ticks":now.ticks}),
        ));
    }
    let pick = live.pick;
    let (ticks, verdict) = match step {
        Step::Advance(ticks) => {
            game::call_connected(pick, live.connection()?, "step", json!({"ticks":ticks}))?;
            (*ticks, Verdict::Ready(json!({"ticks":start.ticks + ticks})))
        }
        Step::Ui {
            name,
            field,
            equals,
        } => {
            let list: UiList = live.connection()?.call_as("ui", Value::Null)?;
            (0, data(list, name, field, equals, start.ticks))
        }
        Step::Press { ui, node, ticks } => {
            let params = json!({"ui":ui,"node":node,"ticks":ticks});
            let answer = match game::call_connected(pick, live.connection()?, "press", params) {
                Ok(answer) => answer,
                Err(error) if error.code.starts_with("ui.") => {
                    return Ok(Verdict::Failed(
                        json!({"ui":ui,"node":node,"ticks":start.ticks,"error":error}),
                    ));
                }
                Err(error) => return Err(error),
            };
            let pressed: Pressed = serde_json::from_str(answer.get())
                .map_err(|err| Failure::new(gg_api::codes::API_PROTOCOL, err.to_string()))?;
            let hit = pressed.ui == *ui
                && pressed.node == *node
                && pressed.events.iter().any(|e| {
                    e.ui == *ui && e.node.as_ref() == Some(node) && e.kind == UiEventKind::Pressed
                });
            let evidence = json!({"ui":ui,"node":node,"ticks":pressed.ticks,"pressed":hit});
            let result = if pressed.ticks != start.ticks + ticks {
                Verdict::Incomplete(json!({"expected_tick":start.ticks + ticks,"event":evidence}))
            } else if hit {
                Verdict::Ready(evidence)
            } else {
                Verdict::Failed(
                    json!({"expected":"pressed","actual":pressed.events,"ui":ui,"node":node,"ticks":pressed.ticks}),
                )
            };
            (*ticks, result)
        }
        _ => unreachable!("only UI checks and local play reach here"),
    };
    let end = live.status()?;
    let expected_tick = start.ticks + ticks;
    let revision = end.observation.as_ref().map(|o| &o.revision);
    if !end.paused || revision != Some(&now.revision) || end.ticks != expected_tick {
        return Ok(Verdict::Superseded(
            json!({"reason":"play_changed","expected_tick":expected_tick,"ticks":end.ticks,"expected_revision":now.revision,"revision":revision}),
        ));
    }
    live.cursor = Some((now.revision, end.ticks));
    Ok(verdict)
}

fn data(list: UiList, name: &str, field: &str, expected: &Value, ticks: u64) -> Verdict {
    let mut matches = list.uis.iter().filter(|ui| ui.name == name);
    let Some(ui) = matches.next() else {
        return Verdict::Failed(json!({"ui":name,"ticks":ticks,"reason":"absent"}));
    };
    if matches.next().is_some() {
        return Verdict::Incomplete(json!({"ui":name,"ticks":ticks,"reason":"ambiguous"}));
    }
    let actual = ui.data.get(field);
    let mut evidence =
        json!({"ui":name,"path":ui.path,"field":field,"actual":actual,"ticks":ticks});
    if !ui.drawn || !ui.showing {
        evidence["reason"] = json!("not_drawn");
        return Verdict::Incomplete(evidence);
    }
    if actual != Some(expected) {
        evidence["expected"] = expected.clone();
        return Verdict::Failed(evidence);
    }
    Verdict::Ready(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ui_difference_names_the_source_tick_and_actual_value() {
        let list = |drawn: bool| {
            serde_json::from_value(json!({"view":[480,270],"uis":[{
                "name":"fight","asset":"fight","path":"ui/fight.ui","theme":null,"drawn":drawn,
                "showing":true,"runs":1,"input":true,"focus":null,"nodes":[],"data":{"turn":2}
            }]}))
            .unwrap()
        };
        let read = |drawn, turn| data(list(drawn), "fight", "turn", &json!(turn), 8);
        assert!(matches!(read(true, 2), Verdict::Ready(_)));
        assert!(matches!(read(false, 2), Verdict::Incomplete(_)));
        let Verdict::Failed(difference) = read(true, 1) else {
            panic!("wrong turn")
        };
        assert_eq!(
            difference,
            json!({"ui":"fight","path":"ui/fight.ui","ticks":8,"field":"turn","expected":1,"actual":2})
        );
    }
}
