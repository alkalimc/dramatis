//! The host against real child processes: the example plugin and deliberately broken ones.
//! Needs Python; the test is skipped (and says so) where there is none. No network.

use std::path::{Path, PathBuf};
use std::process::Command;

use plugin::{Audience, Fail, Host};
use serde_json::json;

use plugin_api::{Context, PackInfo};
struct Fixture;
impl plugin_api::Context for Fixture {
    fn pack(&self) -> &PackInfo {
        static PACK: std::sync::OnceLock<PackInfo> = std::sync::OnceLock::new();
        PACK.get_or_init(|| PackInfo {
            name: "toy".into(),
            version: "1.2.0".into(),
            ..Default::default()
        })
    }
    fn fields(&self, _: Option<&str>) -> serde_json::Value {
        json!({"session_id":"1","channel":{"id":"4"}})
    }
}

fn python() -> Option<&'static str> {
    ["python3", "python"].into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

/// A fresh plugins folder under the system temp dir.
fn home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sermo-plugin-test-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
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

fn example(dir: &Path, py: &str) {
    let src = Path::new(&std::env::var_os("CARGO_MANIFEST_DIR").expect("run with cargo test"))
        .join("../../../examples/plugins/dice");
    let dst = dir.join("dice");
    copy_dir(&src, &dst);
    let manifest = std::fs::read_to_string(dst.join("plugin.toml")).unwrap();
    std::fs::write(
        dst.join("plugin.toml"),
        manifest.replace("\"python3\"", &format!("\"{py}\"")),
    )
    .unwrap();
}

/// A plugin whose whole program is `code`, taking the given hooks.
fn script(dir: &Path, py: &str, name: &str, hooks: &str, timeout_ms: u32, code: &str) {
    let d = dir.join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("p.py"), code).unwrap();
    std::fs::write(
        d.join("plugin.toml"),
        format!(
            "name = \"{name}\"\nprotocol = 1\ncommand = [\"{py}\", \"p.py\"]\nhooks = {hooks}\ntimeout_ms = {timeout_ms}\n"
        ),
    )
    .unwrap();
}

fn host(dir: &Path) -> Host {
    Host::new(dir.to_path_buf(), Some(dir.join("logs")), "test")
}

/// Answers `initialize`, then runs `body` for each following request line.
fn serve(body: &str) -> String {
    format!(
        "import sys, json, time\nfor line in sys.stdin:\n    req = json.loads(line)\n    if req.get('method') == 'initialize':\n        print(json.dumps({{'id': req['id'], 'result': {{}}}}), flush=True)\n        continue\n{}\n",
        body.lines()
            .map(|l| format!("    {l}"))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

#[test]
fn disabled_by_default_and_listed() {
    let Some(py) = python() else {
        return eprintln!("skipped: no python");
    };
    let dir = home("list");
    example(&dir, py);
    std::fs::create_dir_all(dir.join("broken")).unwrap();
    std::fs::write(dir.join("broken/plugin.toml"), "name = \"x\"").unwrap();
    let h = host(&dir);
    assert!(h.tools(Audience::Host, Fixture.pack()).is_empty());
    assert!(h.prompt_lines("", &Fixture).is_empty());
    let list = h.list(Some(Fixture.pack()));
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].name, "broken");
    assert!(list[0].problem.is_some() && !list[0].enabled);
    assert_eq!(list[1].name, "dice");
    assert!(!list[1].enabled && list[1].problem.is_none());
    assert_eq!(list[1].tools, vec!["dice__roll"]);
    assert!(h.set_enabled("broken", true).is_err());
    assert!(h.set_enabled("nope", true).is_err());
    h.set_enabled("dice", true).unwrap();
    assert!(h.list(Some(Fixture.pack()))[1].enabled);
    // A second client must not offer stale tools after the first revokes access.
    let other = host(&dir);
    assert_eq!(other.tools(Audience::Persons, Fixture.pack()).len(), 1);
    h.set_enabled("dice", false).unwrap();
    assert!(other.tools(Audience::Persons, Fixture.pack()).is_empty());
    assert!(h.tools(Audience::Persons, Fixture.pack()).is_empty());
}

#[test]
fn example_plugin_hooks() {
    let Some(py) = python() else {
        return eprintln!("skipped: no python");
    };
    let dir = home("example");
    example(&dir, py);
    let h = host(&dir);
    h.set_enabled("dice", true).unwrap();

    let tools = h.tools(Audience::Host, Fixture.pack());
    assert_eq!(tools[0].name, "dice__roll");
    assert_eq!(
        tools[0].parameters["properties"]["sides"]["type"],
        "integer"
    );

    let out = h
        .call_tool(
            Audience::Host,
            "dice__roll",
            r#"{"sides": 6, "count": 3}"#,
            &Fixture,
        )
        .unwrap();
    let (dice, total) = out.split_once(" (total ").unwrap();
    let rolled: Vec<u32> = dice.split(' ').map(|n| n.parse().unwrap()).collect();
    assert_eq!(rolled.len(), 3);
    assert!(rolled.iter().all(|n| (1..=6).contains(n)));
    assert_eq!(total, format!("{})", rolled.iter().sum::<u32>()));

    // A plugin's own error is returned, and does not count as a crash.
    let err = h
        .call_tool(Audience::Host, "dice__roll", r#"{"sides": 1}"#, &Fixture)
        .unwrap_err();
    assert!(matches!(err, Fail::Plugin(_)), "{err:?}");
    let hooks: &dyn plugin_api::Hooks = &h;
    let refusal = hooks.call_tool(Audience::Persons, "dice__roll", r#"{"sides": 1}"#, &Fixture);
    assert!(matches!(refusal, Err(plugin_api::ToolError::Refused(_))));
    assert!(
        h.call_tool(Audience::Host, "dice__roll", r#"{"sides": 6}"#, &Fixture)
            .is_ok()
    );
    assert!(matches!(
        h.call_tool(Audience::Host, "dice__nope", "{}", &Fixture),
        Err(Fail::Off)
    ));

    let masked = h.tool_result(
        "search",
        "{}",
        "write to a.b@example.org today".into(),
        &Fixture,
    );
    assert_eq!(masked, "write to [address] today");
    assert_eq!(
        h.tool_result("search", "{}", "no address".into(), &Fixture),
        "no address"
    );

    // The prompt hook is silent until messages were observed; the message hook is async.
    assert!(h.prompt_lines("", &Fixture).is_empty());
    for id in ["1", "2"] {
        h.notify(plugin_api::Notification {
            hook: plugin::Hook::Message,
            params: json!({"id": id, "text":"hi"}),
            context: std::sync::Arc::new(Fixture),
        });
    }
    let mut lines = Vec::new();
    for _ in 0..50 {
        lines = h.prompt_lines("", &Fixture);
        if lines.iter().any(|line| line.contains('2')) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains('2'), "{lines:?}");
}

#[test]
fn failures_are_isolated_and_stop_the_plugin() {
    let Some(py) = python() else {
        return eprintln!("skipped: no python");
    };
    let dir = home("failures");
    script(
        &dir,
        py,
        "crash",
        "[\"prompt\"]",
        1000,
        &serve("sys.exit(1)"),
    );
    script(
        &dir,
        py,
        "hang",
        "[\"prompt\"]",
        100,
        &serve("time.sleep(30)"),
    );
    script(
        &dir,
        py,
        "junk",
        "[\"prompt\"]",
        1000,
        &serve("print('not json', flush=True)"),
    );
    script(
        &dir,
        py,
        "huge",
        "[\"prompt\"]",
        1000,
        &serve("print('x' * 200000, flush=True)"),
    );
    script(
        &dir,
        py,
        "chatty",
        "[\"prompt\"]",
        1000,
        &serve(
            "lines = ['  one\\nline  ', ''] + ['y' * 900] * 10\nprint(json.dumps({'id': req['id'], 'result': {'lines': lines}}), flush=True)",
        ),
    );
    script(
        &dir,
        py,
        "gone",
        "[\"prompt\"]",
        1000,
        "raise SystemExit(0)\n",
    );
    let h = host(&dir);
    for name in ["crash", "hang", "junk", "huge", "chatty", "gone"] {
        h.set_enabled(name, true).unwrap();
    }
    let started = std::time::Instant::now();
    for round in 0..4 {
        let lines = h.prompt_lines("hi", &Fixture);
        // Only the chatty plugin contributes; the others never break the turn.
        assert!(lines[0] == "one line", "{lines:?}");
        assert!(
            lines.len() <= 1 + plugin::host::LINES_MAX,
            "round {round}: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .all(|l| l.chars().count() <= plugin::host::LINE_CHARS)
        );
        assert!(
            lines.iter().map(|l| l.chars().count()).sum::<usize>()
                <= plugin::host::LINES_TOTAL_CHARS
        );
    }
    assert!(started.elapsed().as_secs() < 20);
    let list = h.list(Some(Fixture.pack()));
    let status = |n: &str| list.iter().find(|l| l.name == n).unwrap().status.clone();
    for n in ["crash", "hang", "junk", "huge", "gone"] {
        assert!(
            status(n).is_some_and(|s| s.contains("stopped")),
            "{n}: {:?}",
            status(n)
        );
    }
    assert_eq!(status("chatty"), None);
    // Turning a stopped plugin off and on gives it another chance.
    h.set_enabled("crash", false).unwrap();
    h.set_enabled("crash", true).unwrap();
    assert_eq!(
        h.list(Some(Fixture.pack()))
            .iter()
            .find(|l| l.name == "crash")
            .unwrap()
            .status,
        None
    );
}

#[test]
fn plugins_get_a_minimal_environment() {
    let Some(py) = python() else {
        return eprintln!("skipped: no python");
    };
    // Seed only a child test process. Mutating the environment of the parallel
    // test runner can race with unrelated plugin launches.
    if std::env::var_os("SERMO_TEST_SECRET").is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "plugins_get_a_minimal_environment"])
            .env("SERMO_TEST_SECRET", "test-only")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = home("env");
    script(
        &dir,
        py,
        "env",
        "[\"prompt\"]",
        2000,
        &serve(
            "import os\nprint(json.dumps({'id': req['id'], 'result': {'lines': [','.join(sorted(k for k in os.environ if k.startswith('SERMO_')))]}}), flush=True)",
        ),
    );
    let h = host(&dir);
    h.set_enabled("env", true).unwrap();
    let lines = h.prompt_lines("", &Fixture);
    assert_eq!(lines, vec!["SERMO_PLUGIN_DIR,SERMO_PLUGIN_NAME"]);
}

#[test]
fn dispatch_checks_the_audience_even_for_a_guessed_tool_name() {
    use plugin_api::{Hook, Hooks, ToolError};

    let dir = home("audience");
    let folder = dir.join("private");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("plugin.toml"),
        r#"
name = "private"
protocol = 1
command = ["./never-launched"]
[[tools]]
name = "notes"
description = "For host use."
audience = "host"
"#,
    )
    .unwrap();
    let h = host(&dir);
    h.set_enabled("private", true).unwrap();
    let hooks: &dyn Hooks = &h;
    assert_eq!(hooks.tools(Audience::Host, Fixture.pack()).len(), 1);
    assert!(hooks.tools(Audience::Persons, Fixture.pack()).is_empty());
    assert!(!hooks.interested(Hook::Prompt));
    assert_eq!(
        hooks.call_tool(Audience::Persons, "private__notes", "{}", &Fixture),
        Err(ToolError::Unavailable)
    );
    // There was no attempt to start the nonexistent command.
    assert_eq!(h.list(Some(Fixture.pack()))[0].status, None);
}

#[test]
fn concurrent_settings_changes_do_not_overwrite_each_other() {
    let dir = home("concurrent");
    let h = host(&dir);
    let names = ["a", "b", "c", "d", "e"];
    for name in names {
        script(&dir, "unused", name, "['message']", 100, "");
    }
    let barrier = std::sync::Barrier::new(names.len());
    std::thread::scope(|scope| {
        for name in names {
            let h = &h;
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                h.set_enabled(name, true).unwrap();
            });
        }
    });
    let list = host(&dir).list(Some(Fixture.pack()));
    assert_eq!(list.len(), names.len());
    assert!(list.iter().all(|p| p.enabled));
}

#[test]
fn unmet_dependencies_pause_every_hook_without_changing_the_switch() {
    struct Active(PackInfo);
    impl Context for Active {
        fn pack(&self) -> &PackInfo {
            &self.0
        }
        fn fields(&self, _: Option<&str>) -> serde_json::Value {
            panic!("incompatible context was projected")
        }
    }
    let dir = home("ranges");
    let file = dir.join("probe/plugin.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let manifest = r#"
name = "probe"
protocol = 1
command = ["unused"]
requires_app = ">=1.2.0, <2.0.0"
packs = { toy = ">=1.2.0, <2.0.0", alternative = "=3.0.0" }
extension = "voice"
extension_versions = [1, 3]
hooks = ["prompt", "tool_result", "message"]
[[tools]]
name = "cue"
description = "Choose a cue."
"#;
    std::fs::write(&file, manifest).unwrap();
    let h = Host::new(dir.clone(), None, "1.3.0");
    h.set_enabled("probe", true).unwrap();
    let switches = || std::fs::read(dir.join("enabled.toml")).unwrap();
    let original = switches();
    let mut toy = Fixture.pack().clone();
    let missing = toy.clone();
    toy.extensions.insert("voice".into(), 3);
    let mut stale = toy.clone();
    stale.extensions.insert("voice".into(), 2);
    let mut other = toy.clone();
    other.name = "different".into();
    let mut old = toy.clone();
    old.version = "1.1.9".into();
    let mut future = toy.clone();
    future.version = "2.0.0".into();
    let mut unknown = toy.clone();
    unknown.version.clear();
    let active = || {
        let list = h.list(Some(&toy));
        assert!(list[0].enabled && list[0].inactive.is_none());
        assert_eq!(h.tools(Audience::Persons, &toy).len(), 1);
        assert_eq!(switches(), original);
    };
    active();
    for pack in [missing, stale, other, old, future, unknown] {
        let context = Active(pack);
        let list = h.list(Some(context.pack()));
        assert!(list[0].enabled && list[0].inactive.is_some() && list[0].problem.is_none());
        assert!(h.tools(Audience::Persons, context.pack()).is_empty());
        assert_eq!(
            h.call_tool(Audience::Persons, "probe__cue", "{}", &context),
            Err(Fail::Off)
        );
        assert!(h.prompt_lines("private", &context).is_empty());
        assert_eq!(
            h.tool_result("t", "{}", "output".into(), &context),
            "output"
        );
        active();
    }
    let old_host = Host::new(dir.clone(), None, "1.1.0");
    assert!(old_host.tools(Audience::Persons, &toy).is_empty());
    assert_eq!(
        old_host.list(Some(&toy))[0].inactive.as_ref().unwrap().code,
        plugin_api::InactiveCode::App
    );
    assert!(h.list(None)[0].inactive.is_some());
    for bad in [
        manifest.replace("=3.0.0", "bad"),
        manifest.replace(">=1.2.0, <2.0.0", "oops"),
        manifest.replace("[1, 3]", "[]"),
        manifest.replace("extension = \"voice\"", ""),
    ] {
        assert!(plugin::Manifest::parse(&bad, "probe").is_err());
    }
    // A broken upgrade may still have permission on disk. Users can revoke it.
    std::fs::write(&file, manifest.replace("protocol = 1", "protocol = 2")).unwrap();
    let invalid = &h.list(Some(&toy))[0];
    assert!(invalid.enabled && invalid.problem.is_some());
    assert!(h.tools(Audience::Persons, &toy).is_empty());
    h.set_enabled("probe", false).unwrap();
    std::fs::write(&file, manifest).unwrap();
    assert!(!h.list(Some(&toy))[0].enabled);
    assert!(h.tools(Audience::Persons, &toy).is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saved_consent_never_expands_to_new_hooks_tools_or_fields() {
    use plugin_api::Hooks;
    let dir = home("auth");
    let folder = dir.join("sample");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("plugin.toml");
    let initial = r#"name="sample"
protocol=1
command=["unused"]
hooks=["message"]"#;
    std::fs::write(&file, initial).unwrap();
    let h = host(&dir);
    h.configure("sample", true, &["hook:message".into()])
        .unwrap();
    let upgraded = initial.replace("[\"message\"]", "[\"message\",\"prompt\",\"tool_result\"]");
    std::fs::write(
        &file,
        format!(
            r#"{upgraded}
channel_members=true
state_version=1
extension="voice"
[[tools]]
name="cue"
description="Choose"
audience="host""#
        ),
    )
    .unwrap();
    let listing = h.list(Some(Fixture.pack())).remove(0);
    assert_eq!(listing.granted, ["hook:message"]);
    assert_eq!(listing.requested.len(), 7);
    assert!(h.interested(plugin_api::Hook::Message));
    assert!(!h.interested(plugin_api::Hook::Prompt));
    assert!(h.tools(Audience::Host, Fixture.pack()).is_empty());
    assert_eq!(
        h.call_tool(Audience::Host, "sample__cue", "{}", &Fixture),
        Err(Fail::Off)
    );
    assert!(
        h.configure("sample", true, &["tool:cue:all".into()])
            .is_err()
    );
    h.configure("sample", true, &["tool:cue:host".into()])
        .unwrap();
    assert!(!h.interested(plugin_api::Hook::Message));
    assert_eq!(h.tools(Audience::Host, Fixture.pack()).len(), 1);
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("audience=\"host\"", "audience=\"all\"")).unwrap();
    assert!(
        host(&dir)
            .tools(Audience::Persons, Fixture.pack())
            .is_empty()
    );
}

#[test]
fn revocation_from_another_client_covers_handshake_and_delayed_replies() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Pref(AtomicBool);
    impl Context for Pref {
        fn pack(&self) -> &PackInfo {
            Fixture.pack()
        }
        fn fields(&self, _: Option<&str>) -> serde_json::Value {
            json!({})
        }
        fn state(&self) -> Option<&dyn plugin_api::State> {
            Some(self)
        }
    }
    impl plugin_api::State for Pref {
        fn read(&self, _: &str) -> Result<serde_json::Value, plugin_api::StateUnavailable> {
            Ok(json!(null))
        }
        fn replace(
            &self,
            _: &str,
            _: &serde_json::Value,
            _: u16,
            _: &serde_json::Value,
        ) -> Result<(), plugin_api::StateUnavailable> {
            self.0.store(true, Ordering::SeqCst);
            Ok(())
        }
    }
    let Some(py) = python() else { return };
    for stage in ["initialize", "prompt"] {
        let dir = home(stage);
        let folder = dir.join("sample");
        script(
            &dir,
            py,
            "sample",
            "['prompt']",
            3000,
            &format!(
                r#"
import sys, json, time, pathlib
for line in sys.stdin:
    msg = json.loads(line)
    method = msg["method"]
    pathlib.Path(method).touch()
    if method == "{stage}":
        for _ in range(500):
            if pathlib.Path("go").exists(): break
            time.sleep(0.01)
    print(json.dumps({{"id":msg["id"],"result":{{"lines":["stale"],"state":{{}}}}}}),flush=True)
"#
            ),
        );
        let manifest = folder.join("plugin.toml");
        let old = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(manifest, format!("{old}\nstate_version=1")).unwrap();
        let a = host(&dir);
        a.set_enabled("sample", true).unwrap();
        let b = host(&dir);
        let pref = Pref(AtomicBool::new(false));
        std::thread::scope(|s| {
            let call = s.spawn(|| a.prompt_lines("secret", &pref));
            for _ in 0..400 {
                if folder.join(stage).exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(folder.join(stage).exists());
            b.configure("sample", false, &[]).unwrap();
            // An identical new grant must not reactivate an old payload.
            if stage == "initialize" {
                b.set_enabled("sample", true).unwrap();
            }
            std::fs::write(folder.join("go"), "").unwrap();
            assert!(call.join().unwrap().is_empty());
        });
        assert!(!pref.0.load(Ordering::SeqCst));
        if stage == "initialize" {
            assert!(!folder.join("prompt").exists());
        }
    }
}

#[test]
fn simultaneous_clients_keep_unrelated_permissions() {
    let dir = home("two-clients");
    for name in ["a", "b"] {
        script(&dir, "unused", name, "['message']", 1000, "");
    }
    let a = host(&dir);
    let b = host(&dir);
    a.set_enabled("a", true).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| a.configure("a", false, &[]).unwrap());
        s.spawn(|| b.configure("b", true, &["hook:message".into()]).unwrap());
    });
    let list = a.list(Some(Fixture.pack()));
    assert!(!list[0].enabled && list[1].enabled);
}

#[test]
fn desktop_requirement_pauses_a_terminal_without_changing_grants() {
    let dir = home("desktop-req");
    let folder = dir.join("visual");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("plugin.toml"),
        r#"
name="visual"
command=["unused"]
protocol=1
[permissions]
events=["message.committed"]
views=["chat.portrait"]
[capabilities]
required=["views.chat.portrait"]
optional=["future.capability"]
"#,
    )
    .unwrap();
    let desktop = Host::new(dir.clone(), None, "1.3.0");
    desktop.set_enabled("visual", true).unwrap();
    let terminal = Host::for_client(dir, None, "1.3.0", true);
    let info = terminal.list(Some(Fixture.pack())).pop().unwrap();
    assert!(info.enabled && info.inactive.unwrap().required == "views.chat.portrait");
    assert!(desktop.list(Some(Fixture.pack()))[0].inactive.is_none());
}
