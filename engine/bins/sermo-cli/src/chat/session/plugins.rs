//! Local plugin permissions and dependency diagnostics for both terminal modes.
use super::*;

impl Session {
    pub(super) async fn plugins(&self, args: &str) {
        // Untrusted descriptions and diagnostics must not draw extra terminal lines.
        let clean = |s: &str| {
            s.chars()
                .take(400)
                .map(|c| {
                    if c.is_control()
                        || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    {
                        ' '
                    } else {
                        c
                    }
                })
                .collect::<String>()
        };
        let words = args.split_whitespace().collect::<Vec<_>>();
        let edit = match words.as_slice() {
            [] => None,
            ["off", name] => Some((*name, false, Vec::new())),
            ["grant", name, scopes @ ..] if !scopes.is_empty() => {
                Some((*name, true, scopes.iter().map(|s| s.to_string()).collect()))
            }
            _ => return self.term.line(&self.msg("cli.plugins.usage")),
        };
        if let Some((name, on, scopes)) = edit
            && let Err(e) = self
                .engine
                .set_plugin_enabled(name.into(), on, scopes)
                .await
        {
            return self.fail(&e);
        }
        let plugins = match self.engine.plugins().await {
            Ok(list) => list,
            Err(e) => return self.fail(&e),
        };
        if plugins.is_empty() {
            return self
                .term
                .line(&self.names.word("plugins.none", "No plugins installed."));
        }
        self.term.line(&self.names.word(
            "plugins.warn",
            "Only enable trusted programs. They run with your system permissions.",
        ));
        self.term.line(&self.names.word("plugins.ask", "Each request or notification includes speaker, conversation ID and public corpus context."));
        for p in plugins {
            let status = self.msg(if p.enabled {
                "cli.plugins.on"
            } else {
                "cli.plugins.off"
            });
            self.term.line(&self.names.say(
                "cli.plugins.list",
                &[
                    ("name", &clean(&p.name)),
                    ("status", &status),
                    ("description", &clean(&p.description)),
                ],
            ));
            for scope in &p.requested {
                let mark = if p.granted.contains(scope) { "x" } else { " " };
                let detail = match scope.as_str() {
                    "hook:prompt" => self.names.word(
                        "plugins.access.prompt",
                        "Read user input and add prompt lines",
                    ),
                    "hook:tool_result" => self.names.word(
                        "plugins.access.tool_result",
                        "Read tool arguments and results, and replace results",
                    ),
                    "hook:message" => self.names.word(
                        "plugins.access.message",
                        "Read posted messages, including user messages",
                    ),
                    "hook:message_delta" => self
                        .names
                        .word("plugins.access.message_delta", "Read text as it is written"),
                    "hook:turn" => self.names.word(
                        "plugins.access.turn",
                        "Observe speaker activity, tool names and failure categories",
                    ),
                    "hook:history" => self.names.word(
                        "plugins.access.history",
                        "Receive message removal and rewind IDs",
                    ),
                    "channel_members" => self.names.word(
                        "plugins.access.channel_members",
                        "Read participant IDs on requests",
                    ),
                    "save_state" => self.names.word(
                        "plugins.access.save_state",
                        "Read and change this plugin’s preferences in each save, including exports",
                    ),
                    _ if scope.starts_with("extension:") => self.names.word_with(
                        "plugins.access.extension",
                        "Read public {name} data for the current speaker",
                        &[("name", &scope.trim_start_matches("extension:"))],
                    ),
                    _ if scope.starts_with("tool:") => {
                        let mut fields = scope.split(':').skip(1);
                        let name = fields.next().unwrap_or_default();
                        let audience = fields.next().unwrap_or_default();
                        self.names.word_with(
                            "plugins.access.tool",
                            "Offer {name} to the model and receive its arguments ({audience})",
                            &[("name", &name), ("audience", &audience)],
                        )
                    }
                    _ => String::new(),
                };
                self.term.line(&format!("  [{mark}] {scope}  {detail}"));
            }
            if let Some(issue) = p.inactive {
                let (key, fallback) = match issue.code.as_str() {
                    "app" => (
                        "plugins.issue.app",
                        "Requires app {required}. Running {actual}.",
                    ),
                    "pack" => (
                        "plugins.issue.pack",
                        "Requires pack {required}. Open pack is {actual}.",
                    ),
                    "pack_version" => (
                        "plugins.issue.pack_version",
                        "Requires {subject} {required}. Open version is {actual}.",
                    ),
                    "extension" => (
                        "plugins.issue.extension",
                        "Requires {subject} format {required}. Found {actual}.",
                    ),
                    "no_pack" => ("plugins.issue.no_pack", "Open a compatible corpus first."),
                    _ => ("plugins.issue.unknown", "A dependency is unavailable."),
                };
                let actual = issue
                    .actual
                    .unwrap_or_else(|| self.names.word("plugins.issue.missing", "unavailable"));
                self.term.line(&self.names.word_with(
                    key,
                    fallback,
                    &[
                        ("subject", &clean(&issue.subject)),
                        ("required", &clean(&issue.required)),
                        ("actual", &clean(&actual)),
                    ],
                ));
            }
            if let Some(reason) = p.problem.or(p.status) {
                self.term.line(&clean(&reason));
            }
        }
        self.term.line(&self.msg("cli.plugins.usage"));
    }
}
