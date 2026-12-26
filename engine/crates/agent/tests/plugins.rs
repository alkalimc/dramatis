//! Plugins in a turn: the hooks reach the model's request without touching the cached
//! prefix, a broken plugin never fails a turn, and the tool list follows the enabled set.
//! Needs Python for the child processes; skipped without it. No network.

mod common;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use api::endpoints::WireApi;
use common::*;
use serde_json::json;

fn python() -> Option<&'static str> {
    ["python3", "python"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let dst = to.join(e.file_name());
        if e.path().is_dir() {
            copy_dir(&e.path(), &dst);
        } else {
            std::fs::copy(e.path(), dst).unwrap();
        }
    }
}

/// A plugins folder holding the example plugin, turned on, and the env that uses it.
fn with_example(
    py: &str,
    extra: impl FnOnce(&Path, &str),
) -> (Env, Arc<plugin::Host>, tempdir::Dir) {
    let dir = tempdir::Dir::new();
    let plugins = dir.0.join("plugins");
    let src = Path::new(&std::env::var_os("CARGO_MANIFEST_DIR").expect("run with cargo test"))
        .join("../../../examples/plugins/dice");
    copy_dir(&src, &plugins.join("dice"));
    let manifest = plugins.join("dice/plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("\"python3\"", &format!("\"{py}\""))).unwrap();
    extra(&plugins, py);
    let host = Arc::new(plugin::Host::new(plugins.clone(), None, "test"));
    host.set_enabled("dice", true).unwrap();
    let e = env(WireApi::Chat);
    (attach(e, host.clone()), host, dir)
}

fn tools_of(body: &serde_json::Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn hooks_reach_the_request_and_leave_the_prefix_alone() {
    let Some(py) = python() else {
        return eprintln!("skipped: no python");
    };
    let (e, _host, _dir) = with_example(py, |_, _| {});
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([
        call("dice__roll", json!({"sides": 6, "count": 2})),
        say("Rolled."),
    ]);
    e.agent
        .send(ch, "roll for me, mail me at a@b.org", None)
        .await
        .unwrap();
    // A notification is asynchronous. Poll through the real channel and session.
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        e.fake.push([say("Again.")]);
        e.agent.send(ch, "once more", None).await.unwrap();
        if e.fake
            .json()
            .last()
            .unwrap()
            .to_string()
            .contains("Note from the dice plugin")
        {
            break;
        }
    }
    let bodies = e.fake.bodies();
    assert_prefix_chain(&bodies);
    let json = e.fake.json();
    for v in &json {
        assert!(
            tools_of(v).contains(&"dice__roll".to_string()),
            "{:?}",
            tools_of(v)
        );
        assert_eq!(head(v), head(&json[0]));
    }
    let text = |i: usize| String::from_utf8(bodies[i].clone()).unwrap();
    // The tool ran in the plugin and its result went back to the model.
    assert!(text(1).contains("(total "));
    // The note joins a turn's own entry, after the cached prefix (asserted above).
    assert!(text(bodies.len() - 1).contains("Note from the dice plugin"));
    assert_eq!(segments(&e.agent, ch).len(), 1);
}

#[tokio::test]
async fn a_broken_plugin_never_fails_a_turn() {
    let Some(py) = python() else {
        return eprintln!("skipped: no python");
    };
    let (e, host, _dir) = with_example(py, |plugins, py| {
        let d = plugins.join("bad");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("p.py"), "import sys\nsys.exit(3)\n").unwrap();
        std::fs::write(
            d.join("plugin.toml"),
            format!(
                "name = \"bad\"\nprotocol = 1\ncommand = [\"{py}\", \"p.py\"]\nhooks = [\"prompt\", \"tool_result\", \"message\"]\n[[tools]]\nname = \"t\"\ndescription = \"Never answers.\"\n"
            ),
        )
        .unwrap();
    });
    host.set_enabled("bad", true).unwrap();
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake
        .push([call("bad__t", json!({})), say("Done."), say("Still here.")]);
    e.agent.send(ch, "try it", None).await.unwrap();
    e.agent.send(ch, "and again", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 3);
    assert_eq!(segments(&e.agent, ch).len(), 1);
    // The failed call came back to the model as an ordinary tool result.
    assert!(e.fake.json()[1].to_string().contains("tool"));
}

#[tokio::test]
async fn turning_a_plugin_off_rolls_the_segment_onto_the_smaller_tool_list() {
    let Some(py) = python() else {
        return eprintln!("skipped: no python");
    };
    let (e, host, _dir) = with_example(py, |_, _| {});
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("a")]);
    e.agent.send(ch, "hi", None).await.unwrap();
    host.set_enabled("dice", false).unwrap();
    e.fake
        .push([call("wrapup", json!({"facts": []})), say("b")]);
    e.agent.send(ch, "hi again", None).await.unwrap();
    assert_eq!(segments(&e.agent, ch).len(), 2);
    let json = e.fake.json();
    assert!(tools_of(&json[0]).contains(&"dice__roll".to_string()));
    assert!(!tools_of(json.last().unwrap()).contains(&"dice__roll".to_string()));
}

// A protocol recorder only. Deliberately makes no assumptions about a renderer.
fn recorder(dir: &Path, py: &str, name: &str, options: &str) {
    let folder = dir.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("plugin.toml"),
        format!(
            r#"
name = "{name}"
command = ["{py}", "record.py"]
{options}
"#
        ),
    )
    .unwrap();
    std::fs::write(
        folder.join("record.py"),
        r#"
import sys, json
for line in sys.stdin:
    req = json.loads(line)
    with open("events", "a", encoding="utf-8") as out:
        print(json.dumps(req), file=out)
    if "id" in req:
        result = {"output":"accepted"} if req["method"] == "tool" else {}
        print(json.dumps({"id":req["id"],"result":result}), flush=True)
"#,
    )
    .unwrap();
}

async fn recorded(
    path: &Path,
    done: impl Fn(&[serde_json::Value]) -> bool,
) -> Vec<serde_json::Value> {
    let mut events = Vec::new();
    for _ in 0..200 {
        events = std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|s| serde_json::from_str(s).ok())
            .collect();
        if done(&events) {
            return events;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("missing notification at {path:?}: {events:?}");
}

fn attach(e: Env, host: Arc<plugin::Host>) -> Env {
    let agent = Arc::try_unwrap(e.agent).ok().unwrap().with_plugins(host);
    Env {
        agent: Arc::new(agent),
        ..e
    }
}

#[tokio::test]
async fn tracks_a_tool_before_speech_and_a_group_handoff() {
    let Some(py) = python() else {
        return eprintln!("skipped: no python");
    };
    let dir = tempdir::Dir::new();
    let options = r#"
protocol = 1
packs = ["fixture"]
channel_members = true
extension = "voice"
hooks = ["message", "message_delta", "turn", "prompt", "tool_result", "history"]
[[tools]]
name = "select"
description = "Choose a cue."
audience = "persons"
[tools.parameters]
required = ["cue"]
[tools.parameters.properties.cue]
type = "string"
enum = ["hello", "idle"]
"#;
    recorder(&dir.0, py, "observer", options);
    recorder(
        &dir.0,
        py,
        "wrong",
        &options.replace("fixture", "different"),
    );
    recorder(
        &dir.0,
        py,
        "plain",
        "protocol = 1\nhooks = ['message', 'prompt', 'tool_result']",
    );
    let host = Arc::new(plugin::Host::new(dir.0.clone(), None, "test"));
    for name in ["observer", "wrong", "plain"] {
        host.set_enabled(name, true).unwrap();
    }
    let ext = json!({
        "voice":{"version":3,"defaults":{"locale":"en"},"persons":{
            "ann":{"key":"ann-voice"},"bo":{"key":"bo-voice"},"dee":{"key":"private-key"}}},
        "other":{"version":1,"defaults":{"key":"not-subscribed"},"persons":{}}
    });
    let e = attach(
        env_in(
            corpus_with_metadata(false, 0, None, Some(&ext.to_string())),
            world::World::in_memory().unwrap(),
            endpoints(WireApi::Chat, true, None),
            retrieve(),
            |_| {},
        ),
        host.clone(),
    );
    let ch = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.fake.push([
        call("observer__select", json!({"cue":"hello"})),
        call("wrong__select", json!({"cue":"hello"})),
        say("Welcome here.\n\u{2192} bo"),
        say("Glad to be here."),
    ]);
    let sent = e.agent.send(ch, "ann, hello", None).await.unwrap();
    let requests = e.fake.json();
    assert!(tools_of(&requests[0]).contains(&"observer__select".into()));
    assert!(!tools_of(&requests[0]).contains(&"wrong__select".into()));
    assert!(requests[1].to_string().contains("accepted"));
    assert!(!requests[0].to_string().contains("ann-voice"));
    assert_prefix_chain(&e.fake.bodies());
    e.agent.rewind(ch, sent).unwrap();
    let events = recorded(&dir.0.join("observer/events"), |rows| {
        rows.iter().any(|r| r["method"] == "history")
    })
    .await;
    assert_eq!(events[0]["params"]["protocol"], 1);
    let params = |method: &str| {
        events
            .iter()
            .filter(|r| r["method"] == method)
            .map(|r| &r["params"])
            .collect::<Vec<_>>()
    };
    let prompt = params("prompt")[0];
    let tool = params("tool")[0];
    assert_eq!(tool["arguments"], json!({"cue":"hello"}));
    let context = &tool["context"];
    assert_eq!(
        context["speaker"],
        json!({"kind":"person","id":"ann","name":"ann"})
    );
    assert_eq!(context["pack"]["name"], "fixture");
    assert_eq!(
        context["channel"],
        json!({"kind":"group","id":ch.0.to_string(),"persons":["ann","bo"]})
    );
    assert_eq!(
        context["extension"],
        json!({"namespace":"voice","version":3,"defaults":{"locale":"en"},"person":{"key":"ann-voice"}})
    );
    assert!(context["turn_id"].is_string());
    assert_eq!(context["turn_id"], prompt["context"]["turn_id"]);
    assert_eq!(params("tool_result")[0]["context"], *context);
    let messages = params("message");
    assert_eq!(messages.len(), 3);
    assert!(
        messages[0]["context"]["turn_id"].is_null()
            && messages[0]["context"]["extension"]["person"].is_null()
    );
    assert_eq!(messages[1]["context"]["turn_id"], context["turn_id"]);
    assert_eq!(messages[1]["text"], "Welcome here.");
    assert_eq!(messages[2]["text"], "Glad to be here.");
    assert_eq!(messages[2]["context"]["speaker"]["id"], "bo");
    assert_eq!(
        messages[2]["context"]["extension"]["person"]["key"],
        "bo-voice"
    );
    assert_ne!(messages[2]["context"]["turn_id"], context["turn_id"]);
    for m in &messages[1..] {
        let deltas: Vec<_> = params("message_delta")
            .into_iter()
            .filter(|d| d["id"] == m["id"])
            .collect();
        assert_eq!(deltas[0]["index"], 1);
        assert!(
            deltas
                .iter()
                .all(|d| d["context"]["turn_id"] == m["context"]["turn_id"]
                    && d["context"]["speaker"] == m["context"]["speaker"])
        );
        let text: String = deltas
            .iter()
            .map(|d| d["delta"].as_str().unwrap())
            .collect();
        assert_eq!(text.trim(), m["text"]);
        let notifications: Vec<_> = events
            .iter()
            .filter(|r| {
                r["params"]["context"]["turn_id"] == m["context"]["turn_id"]
                    && r.get("id").is_none()
            })
            .collect();
        assert_eq!(
            notifications.first().unwrap()["params"]["state"]["kind"],
            "thinking"
        );
        assert_eq!(
            notifications.last().unwrap()["params"]["state"]["kind"],
            "done"
        );
    }
    assert_eq!(params("history")[0]["from"], sent.0.to_string());
    assert!(events.iter().skip(1).all(|r| {
        let p = &r["params"];
        p["context"]["session_id"] == context["session_id"]
    }));
    assert!(!dir.0.join("wrong/events").exists());
    let log = json!(events).to_string();
    assert!(!log.contains("private-key") && !log.contains("not-subscribed"));
    let plain = recorded(&dir.0.join("plain/events"), |rows| {
        rows.iter().filter(|r| r["method"] == "message").count() == 3
    })
    .await;
    assert!(
        plain
            .iter()
            .all(|r| r["params"]["context"]["extension"].is_null())
    );
    assert!(!json!(plain).to_string().contains("ann-voice"));
}

#[tokio::test]
async fn a_legacy_pack_supports_host_speech_history_and_cancellation() {
    let Some(py) = python() else {
        return eprintln!("skipped: no python");
    };
    let dir = tempdir::Dir::new();
    recorder(
        &dir.0,
        py,
        "observer",
        "protocol = 1\nextension = 'unknown'\nhooks = ['turn','message','history']",
    );
    let host = Arc::new(plugin::Host::new(dir.0.clone(), None, "test"));
    host.set_enabled("observer", true).unwrap();
    let e = attach(env(WireApi::Chat), host);
    let ch = e.agent.with_world(|w| world::channel::host(w).unwrap());
    e.fake.push([say("Here to help."), Reply::Pending]);
    e.agent.send(ch, "hello", None).await.unwrap();
    let id = e.agent.history(ch, None, 1).unwrap()[0].id.0.clone();
    e.agent
        .delete_message(ch, world::MessageId(id.parse().unwrap()))
        .unwrap();
    let other = e.agent.open_direct(&p("ann")).unwrap();
    let mut run = Box::pin(e.agent.send(other, "wait", None));
    tokio::select! {
        _ = &mut run => panic!("expected pending call"),
        _ = async { while e.fake.left()!=0 {tokio::task::yield_now().await;} } => (),
    }
    drop(run);
    let log = recorded(&dir.0.join("observer/events"), |rows| {
        rows.iter()
            .any(|r| r["params"]["state"]["reason"] == "cancelled")
    })
    .await;
    assert!(
        log.iter()
            .any(|r| r["params"]["context"]["speaker"]["name"] == "Hostess"
                && r["params"]["text"] == "Here to help.")
    );
    assert!(
        log.iter()
            .any(|r| r["params"]["kind"] == "removed" && r["params"]["id"] == id)
    );
    assert!(
        log.iter().all(
            |r| r["params"]["context"]["extension"].is_null() && r["method"] != "message_delta"
        )
    );
    let end = &log.last().unwrap()["params"];
    assert_eq!(end["context"]["speaker"]["id"], "ann");
    assert!(
        log.iter()
            .any(|r| r["params"]["state"]["kind"] == "thinking"
                && r["params"]["context"]["turn_id"] == end["context"]["turn_id"])
    );
}

#[tokio::test]
async fn request_state_obeys_consent_and_downgrade_without_leaking_members() {
    let Some(py) = python() else {
        return;
    };
    let dir = tempdir::Dir::new();
    let name = "prefs";
    let folder = dir.0.join(name);
    recorder(
        &dir.0,
        py,
        name,
        r#"
protocol=1
state_version=2
channel_members=true
hooks=["prompt"]"#,
    );
    let file = folder.join("record.py");
    let script = std::fs::read_to_string(&file)
        .unwrap()
        .replace("else {}", r#"else {"lines":[], "state":{"choice":"new"}}"#);
    std::fs::write(&file, script).unwrap();
    let host = Arc::new(plugin::Host::new(dir.0.clone(), None, "test"));
    let e = attach(env(WireApi::Chat), host.clone());
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    let null = serde_json::Value::Null;
    let read = || {
        e.agent
            .with_world(|w| world::plugin_state::read(w, name).unwrap())
    };
    let record = |version| {
        e.agent.with_world(|w| {
            world::plugin_state::replace(
                w,
                name,
                &world::plugin_state::read(w, name).unwrap(),
                version,
                &json!({"choice":"existing"}),
            )
            .unwrap()
        })
    };
    let last = || {
        std::fs::read_to_string(folder.join("events"))
            .unwrap()
            .lines()
            .filter_map(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .rfind(|v| v["method"] == "prompt")
            .unwrap()
    };
    record(1);
    host.configure(name, true, &["hook:prompt".into()]).unwrap();
    e.fake.push([say("First.")]);
    e.agent.send(ch, "one", None).await.unwrap();
    let r = last();
    assert!(r["params"].get("state").is_none());
    assert!(r["params"]["context"]["channel"].get("persons").is_none());
    assert_eq!(read()["version"], 1);
    host.configure(name, true, &["hook:prompt".into(), "save_state".into()])
        .unwrap();
    e.fake.push([say("Second.")]);
    e.agent.send(ch, "two", None).await.unwrap();
    assert_eq!(
        last()["params"]["state"],
        json!({"version":1,"data":{"choice":"existing"}})
    );
    assert_eq!(read(), json!({"version":2,"data":{"choice":"new"}}));
    record(3);
    host.set_enabled(name, true).unwrap();
    e.fake.push([say("Third.")]);
    e.agent.send(ch, "three", None).await.unwrap();
    assert!(last()["params"].get("state").is_none());
    assert_ne!(last()["params"]["context"]["channel"]["persons"], null);
    assert_eq!(read()["version"], 3);
}
