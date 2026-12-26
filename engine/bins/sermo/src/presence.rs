//! The decisions behind the Dock icon and the system notifications, kept apart from the
//! Tauri calls so they can be tested: whether the app shows in the Dock, and which
//! arrivals become a notification and what it says.

use std::collections::VecDeque;
use std::path::PathBuf;

use api::types::Author;

/// Keep a way back into the app if the menu bar is unavailable.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dock {
    Shown,
    Hidden,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn dock_for(window_visible: bool, tray_visible: bool) -> Dock {
    if window_visible || !tray_visible {
        Dock::Shown
    } else {
        Dock::Hidden
    }
}

/// AppKit can park a blocked status item below the screen. Screen origins
/// are not necessarily zero when multiple displays are attached.
#[cfg(any(target_os = "macos", test))]
pub fn on_menu_bar(
    (x, y, width, height): (f64, f64, f64, f64),
    (left, bottom, screen_width, screen_height): (f64, f64, f64, f64),
) -> bool {
    let top = bottom + screen_height;
    width > 0.0
        && height > 0.0
        && x < left + screen_width
        && x + width > left
        && y < top
        && y + height >= top - height
}

/// A notification is for someone who is not looking: the window is hidden or another
/// app has the focus.
pub fn unattended(window_visible: bool, window_focused: bool) -> bool {
    !(window_visible && window_focused)
}

/// Whether persons may come to the user on the scheduled step: with the window shown, or
/// hidden while a notification could still reach the user. Hidden with notifications off or
/// in quiet hours nobody would learn of an opening, so no call is spent on one.
pub fn reachable(window_visible: bool, may_notify: bool) -> bool {
    window_visible || may_notify
}

/// What a notification says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrival {
    pub title: String,
    pub body: String,
}

/// How much of a line the notification shows.
const PREVIEW: usize = 140;

/// Ids of the messages already notified, so a message announced twice (an event and the
/// external watcher, a replay) is notified once.
#[derive(Debug, Default)]
pub struct Recent(VecDeque<String>);

impl Recent {
    const KEEP: usize = 256;

    /// Remember `id`; `false` when it was already there.
    pub fn first(&mut self, id: &str) -> bool {
        if self.0.iter().any(|x| x == id) {
            return false;
        }
        if self.0.len() == Self::KEEP {
            self.0.pop_front();
        }
        self.0.push_back(id.to_owned());
        true
    }
}

/// Who the title names, and how the text is cleaned.
pub struct Style<'a> {
    pub host_name: &'a str,
    pub scene: (&'a str, &'a str),
}

/// The notification for a stored message, or `None` when it is the user's own, was
/// already notified, or has nothing to show. `display` gives a person's name.
pub fn arrival(
    author: &Author,
    id: &str,
    text: &str,
    style: &Style<'_>,
    display: impl Fn(&str) -> String,
    recent: &mut Recent,
) -> Option<Arrival> {
    let title = match author {
        Author::User => return None,
        Author::Host => style.host_name.to_owned(),
        Author::Person { id } => display(&id.0),
    };
    let body = preview(text, style.scene);
    if body.is_empty() || !recent.first(id) {
        return None;
    }
    Some(Arrival { title, body })
}

/// The picture a notification shows. A message in a group shows the group's picture
/// (`group` is `Some` only for a group; it yields the picture, or `None` when no face of
/// the group is cached). A direct chat and the host's own channel show the speaker's face
/// ([`speaker_image`]), since the title already names who wrote in a group. The user's own
/// messages never notify. Only pictures already on disk count, so a missing one means no
/// picture and the notification goes out without waiting for a fetch.
pub fn notice_image(
    author: &Author,
    group: Option<impl FnOnce() -> Option<PathBuf>>,
    person: impl Fn(&str) -> Option<PathBuf>,
    host: impl Fn() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if matches!(author, Author::User) {
        return None;
    }
    match group {
        Some(group) => group(),
        None => speaker_image(author, person, host),
    }
}

/// The picture for a speaker's own face: the person's, or the host's portrait. Only
/// pictures already on disk count (`person` and `host` look in the cache).
pub fn speaker_image(
    author: &Author,
    person: impl Fn(&str) -> Option<PathBuf>,
    host: impl Fn() -> Option<PathBuf>,
) -> Option<PathBuf> {
    match author {
        Author::User => None,
        Author::Host => host(),
        Author::Person { id } => person(&id.0),
    }
}

/// The first spoken line without citation marks, cut to a short length. A message made
/// only of scene description shows that description instead.
pub fn preview(text: &str, scene: (&str, &str)) -> String {
    let clean = api::cites::strip(text);
    let mut speech = None;
    let mut action = None;
    for line in clean.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match api::cites::scene_inner(line, scene.0, scene.1) {
            Some(inner) => action = action.or(Some(inner)),
            None => {
                speech = Some(line);
                break;
            }
        }
    }
    let line = speech.or(action).unwrap_or_default();
    if line.chars().count() <= PREVIEW {
        return line.to_owned();
    }
    let mut cut: String = line.chars().take(PREVIEW - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('\u{2026}');
    cut
}

/// The tray's text next to the icon: the number of arrivals nobody has looked at yet.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn badge(unread: u32) -> Option<String> {
    (unread > 0).then(|| unread.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use api::types::PersonId;

    fn style() -> Style<'static> {
        Style {
            host_name: "Host",
            scene: ("(", ")"),
        }
    }

    fn person(id: &str) -> Author {
        Author::Person {
            id: PersonId(id.into()),
        }
    }

    fn name(id: &str) -> String {
        format!("Name of {id}")
    }

    #[test]
    fn the_speaker_shows_their_own_face() {
        let p = |id: &str| (id != "bare").then(|| PathBuf::from(format!("/m/{id}.png")));
        let h = || Some(PathBuf::from("/m/host.png"));
        assert_eq!(
            speaker_image(&person("amy"), p, h),
            Some(PathBuf::from("/m/amy.png"))
        );
        assert_eq!(
            speaker_image(&Author::Host, p, h),
            Some(PathBuf::from("/m/host.png"))
        );
        // Not cached yet: no picture, and no other person's stands in.
        assert_eq!(speaker_image(&person("bare"), p, h), None);
        assert_eq!(speaker_image(&Author::Host, p, || None), None);
        assert_eq!(speaker_image(&Author::User, p, h), None);
    }

    #[test]
    fn a_group_shows_its_own_picture_and_the_rest_the_speaker() {
        let p = |id: &str| Some(PathBuf::from(format!("/m/{id}.png")));
        let h = || Some(PathBuf::from("/m/host.png"));
        let grid = || Some(PathBuf::from("/m/group.png"));
        let none = None::<fn() -> Option<PathBuf>>;
        // In a group, whoever spoke (a person or the host), the group's picture.
        assert_eq!(
            notice_image(&person("amy"), Some(grid), p, h),
            Some(PathBuf::from("/m/group.png"))
        );
        assert_eq!(
            notice_image(&Author::Host, Some(grid), p, h),
            Some(PathBuf::from("/m/group.png"))
        );
        // A group with no face cached has no picture; the speaker's does not stand in.
        assert_eq!(notice_image(&person("amy"), Some(|| None), p, h), None);
        // Direct chats and the host's channel (no group): the speaker.
        assert_eq!(
            notice_image(&person("amy"), none, p, h),
            Some(PathBuf::from("/m/amy.png"))
        );
        assert_eq!(
            notice_image(&Author::Host, none, p, h),
            Some(PathBuf::from("/m/host.png"))
        );
        // The user's own messages carry nothing.
        assert_eq!(notice_image(&Author::User, Some(grid), p, h), None);
    }

    #[test]
    fn the_dock_follows_the_window() {
        assert_eq!(dock_for(true, true), Dock::Shown);
        assert_eq!(dock_for(true, false), Dock::Shown);
        assert_eq!(dock_for(false, true), Dock::Hidden);
        assert_eq!(dock_for(false, false), Dock::Shown);
    }

    #[test]
    fn only_a_status_item_on_the_display_counts_as_a_way_back() {
        let main = (0., 0., 1280., 832.);
        assert!(!on_menu_bar((0., -22., 42., 22.), main));
        assert!(!on_menu_bar((0., 832., 42., 0.), main));
        assert!(!on_menu_bar((-42., 810., 42., 22.), main));
        assert!(on_menu_bar((900., 803., 36., 22.), main));
        assert!(on_menu_bar(
            (-100., 1078., 36., 22.),
            (-1440., 200., 1440., 900.)
        ));
    }

    #[test]
    fn a_hidden_window_is_reachable_only_through_notifications() {
        assert!(reachable(true, false));
        assert!(reachable(false, true));
        assert!(!reachable(false, false));
    }

    #[test]
    fn only_a_window_in_front_is_attended() {
        assert!(!unattended(true, true));
        assert!(unattended(true, false));
        assert!(unattended(false, false));
        assert!(unattended(false, true));
    }

    #[test]
    fn a_person_titles_with_their_name_and_the_host_with_its_own() {
        let mut r = Recent::default();
        let a = arrival(&person("p1"), "m1", "Hello", &style(), name, &mut r).unwrap();
        assert_eq!((a.title.as_str(), a.body.as_str()), ("Name of p1", "Hello"));
        let h = arrival(&Author::Host, "m2", "Due today", &style(), name, &mut r).unwrap();
        assert_eq!(h.title, "Host");
    }

    #[test]
    fn the_users_own_lines_never_notify() {
        let mut r = Recent::default();
        assert!(arrival(&Author::User, "m1", "Hi", &style(), name, &mut r).is_none());
    }

    #[test]
    fn a_message_notifies_once() {
        let mut r = Recent::default();
        assert!(arrival(&person("p"), "m1", "a", &style(), name, &mut r).is_some());
        assert!(arrival(&person("p"), "m1", "a", &style(), name, &mut r).is_none());
        assert!(arrival(&person("p"), "m2", "a", &style(), name, &mut r).is_some());
    }

    #[test]
    fn the_memory_is_bounded() {
        let mut r = Recent::default();
        for i in 0..Recent::KEEP + 1 {
            assert!(r.first(&i.to_string()));
        }
        assert!(r.first("0"), "the oldest id was forgotten");
        assert!(!r.first("2"));
    }

    #[test]
    fn the_preview_skips_scene_lines_and_citations() {
        assert_eq!(
            preview("(she looks up)\nSee this [#u1]\nMore", ("(", ")")),
            "See this"
        );
        assert_eq!(preview("(she looks up)", ("(", ")")), "she looks up");
        assert_eq!(preview("  \n ", ("(", ")")), "");
    }

    #[test]
    fn a_long_preview_is_cut_on_a_character_boundary() {
        let p = preview(&"w".repeat(500), ("(", ")"));
        assert_eq!(p.chars().count(), PREVIEW);
        assert!(p.ends_with('\u{2026}'));
        let wide = preview(&"\u{00e9}".repeat(500), ("(", ")"));
        assert_eq!(wide.chars().count(), PREVIEW);
    }

    #[test]
    fn an_empty_message_does_not_notify() {
        let mut r = Recent::default();
        assert!(arrival(&person("p"), "m1", "[#u1]", &style(), name, &mut r).is_none());
        assert!(
            arrival(&person("p"), "m1", "now", &style(), name, &mut r).is_some(),
            "an empty one does not use up the id"
        );
    }

    #[test]
    fn the_badge_is_blank_at_zero() {
        assert_eq!(badge(0), None);
        assert_eq!(badge(3).as_deref(), Some("3"));
    }
}
