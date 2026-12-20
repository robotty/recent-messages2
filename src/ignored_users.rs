use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{RwLock, RwLockReadGuard};
use twitch_irc::message::IRCMessage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservedLoginAction {
    NoChange,
    UpdatedIgnoredUser {
        user_id: String,
        new_login: String,
    },
    ClearedStaleLogin {
        cleared_user_id: String,
        stale_login: String,
    },
}

#[derive(Debug, Default)]
struct IgnoredUsersInner {
    /// Maps immutable Twitch `user_id` to its last known lowercase `user_login` (or `None`
    /// if a stale login was cleared after another user took over that username).
    /// `user_login` is cached as a secondary lookup because Twitch IRC `CLEARMSG`
    /// has no `user-id` tag (yet carries the full deleted message text) and
    /// `reply-thread-parent-*` tags do not always include `reply-thread-parent-user-id`.
    users: HashMap<String, Option<String>>,
    /// Maps lowercase `user_login` to the single owning ignored `user_id`.
    /// Kept 1-to-1 with non-`None` entries in `users`.
    logins: HashMap<String, String>,
}

impl IgnoredUsersInner {
    fn assign_login(&mut self, user_id: &str, login: String) {
        if let Some(Some(old_login)) = self.users.get(user_id)
            && old_login != &login
            && self.logins.get(old_login).map(String::as_str) == Some(user_id)
        {
            let old_login = old_login.clone();
            self.logins.remove(&old_login);
        }

        if let Some(prev_owner) = self.logins.insert(login.clone(), user_id.to_owned())
            && prev_owner != user_id
            && let Some(entry) = self.users.get_mut(&prev_owner)
        {
            *entry = None;
        }

        self.users.insert(user_id.to_owned(), Some(login));
    }

    fn remove_user(&mut self, user_id: &str) {
        if let Some(Some(old_login)) = self.users.remove(user_id)
            && self.logins.get(&old_login).map(String::as_str) == Some(user_id)
        {
            self.logins.remove(&old_login);
        }
    }
}

fn to_lowercase_cow(s: &str) -> Cow<'_, str> {
    if s.bytes().all(|b| !b.is_ascii_uppercase()) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.to_ascii_lowercase())
    }
}

#[derive(Debug, Default)]
pub struct IgnoredUsers {
    inner: RwLock<IgnoredUsersInner>,
}

pub struct IgnoredUsersSnapshot<'a> {
    guard: RwLockReadGuard<'a, IgnoredUsersInner>,
}

impl IgnoredUsers {
    pub fn new(entries: impl IntoIterator<Item = (String, Option<String>)>) -> Self {
        let mut inner = IgnoredUsersInner::default();
        for (user_id, user_login) in entries {
            if let Some(login) = user_login {
                inner.assign_login(&user_id, login.to_ascii_lowercase());
            } else {
                inner.users.insert(user_id, None);
            }
        }
        Self {
            inner: RwLock::new(inner),
        }
    }

    pub fn read(&self) -> IgnoredUsersSnapshot<'_> {
        let guard = self
            .inner
            .read()
            .expect("ignored_users RwLock should not be poisoned");
        IgnoredUsersSnapshot { guard }
    }

    pub fn set_ignored(&self, user_id: &str, user_login: &str, ignored: bool) {
        let mut inner = self
            .inner
            .write()
            .expect("ignored_users RwLock should not be poisoned");
        if ignored {
            inner.assign_login(user_id, user_login.to_ascii_lowercase());
        } else {
            inner.remove_user(user_id);
        }
    }

    /// Reconciles an authoritative `(user_id, user_login)` observation from Twitch.
    ///
    /// - If `user_id` is ignored and its cached login differs, updates it (and clears that
    ///   login from any other ignored user that previously held it).
    /// - If `user_id` is not ignored but another ignored user still holds `user_login`, clears
    ///   that stale login so the new owner is not falsely matched.
    pub fn observe_user_login(&self, user_id: &str, user_login: &str) -> ObservedLoginAction {
        let login_lower = to_lowercase_cow(user_login);

        // Fast path: read lock only; avoids write lock and DB writes on normal messages.
        {
            let inner = self
                .inner
                .read()
                .expect("ignored_users RwLock should not be poisoned");
            let id_needs_update = inner
                .users
                .get(user_id)
                .is_some_and(|cached| cached.as_deref() != Some(login_lower.as_ref()));
            let login_is_stale = inner
                .logins
                .get(login_lower.as_ref())
                .is_some_and(|owner_id| owner_id != user_id);
            if !id_needs_update && !login_is_stale {
                return ObservedLoginAction::NoChange;
            }
        }

        let mut inner = self
            .inner
            .write()
            .expect("ignored_users RwLock should not be poisoned");

        if inner.users.contains_key(user_id) {
            if inner.users.get(user_id).and_then(Option::as_deref) == Some(login_lower.as_ref()) {
                return ObservedLoginAction::NoChange;
            }
            let new_login = login_lower.into_owned();
            inner.assign_login(user_id, new_login.clone());
            ObservedLoginAction::UpdatedIgnoredUser {
                user_id: user_id.to_owned(),
                new_login,
            }
        } else if inner
            .logins
            .get(login_lower.as_ref())
            .is_some_and(|owner_id| owner_id != user_id)
        {
            let stale_login = login_lower.into_owned();
            let cleared_user_id = inner
                .logins
                .remove(&stale_login)
                .expect("login presence verified under write lock");
            if let Some(entry) = inner.users.get_mut(&cleared_user_id) {
                *entry = None;
            }
            ObservedLoginAction::ClearedStaleLogin {
                cleared_user_id,
                stale_login,
            }
        } else {
            ObservedLoginAction::NoChange
        }
    }
}

impl IgnoredUsersSnapshot<'_> {
    pub fn is_user_id_ignored(&self, user_id: &str) -> bool {
        self.guard.users.contains_key(user_id)
    }

    pub fn is_user_login_ignored(&self, user_login: &str) -> bool {
        let login_lower = to_lowercase_cow(user_login);
        self.guard.logins.contains_key(login_lower.as_ref())
    }
}

const REDACTED_REPLY_MSG_ID_PREFIX: &str = "rm-redacted";
const REDACTED_REPLY_USER_ID: &str = "0";
const REDACTED_REPLY_USER_LOGIN: &str = "private-user";
const REDACTED_REPLY_DISPLAY_NAME: &str = "private-user";
const REDACTED_REPLY_MSG_BODY: &str =
    "Message not shown (sender keeps messages out of chat history).";

fn reply_parent_status(irc_msg: &IRCMessage, ignored: &IgnoredUsersSnapshot<'_>) -> (bool, bool) {
    let tag_val = |key: &str| irc_msg.tags.0.get(key).map(String::as_str);

    let immediate_parent_ignored = tag_val("reply-parent-user-id")
        .is_some_and(|id| ignored.is_user_id_ignored(id))
        || tag_val("reply-parent-user-login")
            .is_some_and(|login| ignored.is_user_login_ignored(login));

    // Check login as well as user-id because reply-thread-parent-* tags do not always
    // include reply-thread-parent-user-id.
    let thread_parent_ignored = tag_val("reply-thread-parent-user-id")
        .is_some_and(|id| ignored.is_user_id_ignored(id))
        || tag_val("reply-thread-parent-user-login")
            .is_some_and(|login| ignored.is_user_login_ignored(login));

    (immediate_parent_ignored, thread_parent_ignored)
}

fn is_redacted_reply_placeholder(irc_msg: &IRCMessage) -> bool {
    irc_msg
        .tags
        .0
        .get("reply-parent-user-id")
        .is_some_and(|id| id == REDACTED_REPLY_USER_ID)
        && irc_msg
            .tags
            .0
            .get("reply-parent-msg-id")
            .is_some_and(|id| id.starts_with(REDACTED_REPLY_MSG_ID_PREFIX))
}

/// Replaces Twitch reply tags on `irc_msg` with PII-free placeholder `reply-parent-*` tags
/// when the immediate reply parent belongs to an ignored user.
///
/// All `reply-thread-parent-*` tags are removed when the immediate parent is redacted.
/// If only the thread reply parent is ignored, only `reply-thread-parent-*` tags are removed.
pub fn redact_ignored_reply_tags(
    irc_msg: &mut IRCMessage,
    ignored: &IgnoredUsersSnapshot<'_>,
) -> bool {
    let (immediate_parent_ignored, thread_parent_ignored) = reply_parent_status(irc_msg, ignored);

    if !immediate_parent_ignored && !thread_parent_ignored {
        return false;
    }

    if immediate_parent_ignored {
        let synthetic_id = irc_msg
            .tags
            .0
            .get("id")
            .map(String::as_str)
            .filter(|id| !id.is_empty())
            .map_or_else(
                || REDACTED_REPLY_MSG_ID_PREFIX.to_owned(),
                |id| format!("{REDACTED_REPLY_MSG_ID_PREFIX}-{id}"),
            );

        irc_msg.tags.0.retain(|k, _| {
            !k.starts_with("reply-parent-") && !k.starts_with("reply-thread-parent-")
        });
        irc_msg
            .tags
            .0
            .insert("reply-parent-msg-id".to_owned(), synthetic_id);
        irc_msg.tags.0.insert(
            "reply-parent-user-id".to_owned(),
            REDACTED_REPLY_USER_ID.to_owned(),
        );
        irc_msg.tags.0.insert(
            "reply-parent-user-login".to_owned(),
            REDACTED_REPLY_USER_LOGIN.to_owned(),
        );
        irc_msg.tags.0.insert(
            "reply-parent-display-name".to_owned(),
            REDACTED_REPLY_DISPLAY_NAME.to_owned(),
        );
        irc_msg.tags.0.insert(
            "reply-parent-msg-body".to_owned(),
            REDACTED_REPLY_MSG_BODY.to_owned(),
        );
        true
    } else {
        let before = irc_msg.tags.0.len();
        irc_msg
            .tags
            .0
            .retain(|k, _| !k.starts_with("reply-thread-parent-"));
        irc_msg.tags.0.len() != before
    }
}

/// Strips Twitch reply tags from `irc_msg` when the immediate reply parent is an
/// already-redacted placeholder or belongs to an ignored user.
///
/// If only the thread reply parent is ignored, only `reply-thread-parent-*` tags are removed.
pub fn strip_redacted_or_ignored_reply_tags(
    irc_msg: &mut IRCMessage,
    ignored: &IgnoredUsersSnapshot<'_>,
) -> bool {
    let (immediate_parent_ignored, thread_parent_ignored) = reply_parent_status(irc_msg, ignored);
    let immediate_parent_redacted =
        immediate_parent_ignored || is_redacted_reply_placeholder(irc_msg);

    if !immediate_parent_redacted && !thread_parent_ignored {
        return false;
    }

    let before = irc_msg.tags.0.len();
    if immediate_parent_redacted {
        irc_msg.tags.0.retain(|k, _| {
            !k.starts_with("reply-parent-") && !k.starts_with("reply-thread-parent-")
        });
    } else {
        irc_msg
            .tags
            .0
            .retain(|k, _| !k.starts_with("reply-thread-parent-"));
    }
    irc_msg.tags.0.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::TryFrom;
    use twitch_irc::message::{AsRawIRC, PrivmsgMessage};

    fn sample_reply_privmsg(extra_tags: &str) -> IRCMessage {
        let raw = format!(
            "@badge-info=;badges=;color=;display-name=Replier;emotes=;first-msg=0;flags=;id=5b4f63a9-776f-4fce-bf3c-d9707f52e32d;mod=0;{extra_tags}returning-chatter=0;room-id=100;subscriber=0;tmi-sent-ts=1673925983585;turbo=0;user-id=999;user-type= :replier!replier@replier.tmi.twitch.tv PRIVMSG #chan :@someone hi"
        );
        IRCMessage::parse(&raw).unwrap()
    }

    #[test]
    fn add_remove_and_case_insensitive_login() {
        let cache = IgnoredUsers::new([("1".to_owned(), Some("Alice".to_owned()))]);
        {
            let snap = cache.read();
            assert!(snap.is_user_id_ignored("1"));
            assert!(snap.is_user_login_ignored("alice"));
            assert!(snap.is_user_login_ignored("ALICE"));
            assert!(!snap.is_user_id_ignored("2"));
            assert!(!snap.is_user_login_ignored("bob"));
        }

        cache.set_ignored("1", "Alice", false);
        let snap = cache.read();
        assert!(!snap.is_user_id_ignored("1"));
        assert!(!snap.is_user_login_ignored("alice"));
    }

    #[test]
    fn observe_user_login_noop_for_normal_and_current_ignored_user() {
        let cache = IgnoredUsers::new([("123".to_owned(), Some("bob".to_owned()))]);
        assert_eq!(
            cache.observe_user_login("999", "alice"),
            ObservedLoginAction::NoChange
        );
        assert_eq!(
            cache.observe_user_login("123", "BOB"),
            ObservedLoginAction::NoChange
        );
    }

    #[test]
    fn observe_user_login_clears_stale_login_when_another_user_takes_over() {
        let cache = IgnoredUsers::new([("123".to_owned(), Some("bob".to_owned()))]);

        assert_eq!(
            cache.observe_user_login("789", "Bob"),
            ObservedLoginAction::ClearedStaleLogin {
                cleared_user_id: "123".to_owned(),
                stale_login: "bob".to_owned(),
            }
        );
        {
            let snap = cache.read();
            assert!(snap.is_user_id_ignored("123"));
            assert!(!snap.is_user_login_ignored("bob"));
            assert!(!snap.is_user_id_ignored("789"));
        }
        assert_eq!(
            cache.observe_user_login("789", "bob"),
            ObservedLoginAction::NoChange
        );
    }

    #[test]
    fn observe_user_login_updates_renamed_ignored_user() {
        let cache = IgnoredUsers::new([("123".to_owned(), Some("bob".to_owned()))]);

        assert_eq!(
            cache.observe_user_login("123", "Bob_New"),
            ObservedLoginAction::UpdatedIgnoredUser {
                user_id: "123".to_owned(),
                new_login: "bob_new".to_owned(),
            }
        );
        let snap = cache.read();
        assert!(snap.is_user_id_ignored("123"));
        assert!(!snap.is_user_login_ignored("bob"));
        assert!(snap.is_user_login_ignored("bob_new"));
    }

    #[test]
    fn ignored_user_taking_login_transfers_ownership_cleanly() {
        let cache = IgnoredUsers::new([
            ("123".to_owned(), Some("bob".to_owned())),
            ("456".to_owned(), Some("old456".to_owned())),
        ]);

        assert_eq!(
            cache.observe_user_login("456", "bob"),
            ObservedLoginAction::UpdatedIgnoredUser {
                user_id: "456".to_owned(),
                new_login: "bob".to_owned(),
            }
        );
        {
            let snap = cache.read();
            assert!(snap.is_user_id_ignored("123"));
            assert!(snap.is_user_id_ignored("456"));
            assert!(!snap.is_user_login_ignored("old456"));
            assert!(snap.is_user_login_ignored("bob"));
        }

        // Un-ignoring 456 removes "bob" without affecting 123 (whose login was cleared to None).
        cache.set_ignored("456", "bob", false);
        let snap = cache.read();
        assert!(snap.is_user_id_ignored("123"));
        assert!(!snap.is_user_id_ignored("456"));
        assert!(!snap.is_user_login_ignored("bob"));
    }

    #[test]
    fn set_ignored_transfers_login_from_previous_ignored_owner() {
        let cache = IgnoredUsers::new([("123".to_owned(), Some("bob".to_owned()))]);
        cache.set_ignored("456", "BOB", true);
        {
            let snap = cache.read();
            assert!(snap.is_user_id_ignored("123"));
            assert!(snap.is_user_id_ignored("456"));
            assert!(snap.is_user_login_ignored("bob"));
        }

        cache.set_ignored("456", "bob", false);
        let snap = cache.read();
        assert!(snap.is_user_id_ignored("123"));
        assert!(!snap.is_user_login_ignored("bob"));
    }

    #[test]
    fn redact_immediate_reply_parent_replaces_with_placeholder_and_round_trips() {
        let cache = IgnoredUsers::new([("42".to_owned(), Some("ignoreduser".to_owned()))]);
        let mut msg = sample_reply_privmsg(
            "reply-parent-display-name=IgnoredUser;reply-parent-msg-body=secret;reply-parent-msg-id=111;reply-parent-user-id=42;reply-parent-user-login=ignoreduser;reply-thread-parent-display-name=Root;reply-thread-parent-msg-id=000;reply-thread-parent-user-id=77;reply-thread-parent-user-login=root;",
        );
        let snap = cache.read();
        assert!(redact_ignored_reply_tags(&mut msg, &snap));
        assert!(
            !msg.tags
                .0
                .keys()
                .any(|k| k.starts_with("reply-thread-parent-"))
        );

        let raw = msg.as_raw_irc();
        assert!(!raw.contains("IgnoredUser"));
        assert!(!raw.contains("ignoreduser"));
        assert!(!raw.contains("secret"));
        assert!(!raw.contains("=42"));
        assert!(!raw.contains("=111"));

        let parsed = PrivmsgMessage::try_from(IRCMessage::parse(&raw).unwrap()).unwrap();
        let parent = parsed.reply_parent.expect("placeholder reply parent");
        assert_eq!(
            parent.message_id,
            "rm-redacted-5b4f63a9-776f-4fce-bf3c-d9707f52e32d"
        );
        assert_eq!(parent.reply_parent_user.id, "0");
        assert_eq!(parent.reply_parent_user.login, "private-user");
        assert_eq!(parent.reply_parent_user.name, "private-user");
        assert_eq!(
            parent.message_text,
            "Message not shown (sender keeps messages out of chat history)."
        );
    }

    #[test]
    fn strip_redacted_or_ignored_removes_placeholder_and_ignored_parent() {
        let cache = IgnoredUsers::new([("42".to_owned(), Some("ignoreduser".to_owned()))]);
        let snap = cache.read();

        let mut ignored_msg = sample_reply_privmsg(
            "reply-parent-display-name=IgnoredUser;reply-parent-msg-body=secret;reply-parent-msg-id=111;reply-parent-user-id=42;reply-parent-user-login=ignoreduser;reply-thread-parent-display-name=Root;reply-thread-parent-msg-id=000;reply-thread-parent-user-id=77;reply-thread-parent-user-login=root;",
        );
        assert!(strip_redacted_or_ignored_reply_tags(
            &mut ignored_msg,
            &snap
        ));
        assert!(
            !ignored_msg
                .tags
                .0
                .keys()
                .any(|k| k.starts_with("reply-parent-") || k.starts_with("reply-thread-parent-"))
        );
        let parsed = PrivmsgMessage::try_from(ignored_msg).unwrap();
        assert!(parsed.reply_parent.is_none());

        let mut placeholder_msg = sample_reply_privmsg(
            "reply-parent-display-name=private-user;reply-parent-msg-body=Message\\snot\\sshown\\s(sender\\skeeps\\smessages\\sout\\sof\\schat\\shistory).;reply-parent-msg-id=rm-redacted-5b4f63a9-776f-4fce-bf3c-d9707f52e32d;reply-parent-user-id=0;reply-parent-user-login=private-user;",
        );
        assert!(strip_redacted_or_ignored_reply_tags(
            &mut placeholder_msg,
            &snap
        ));
        assert!(
            !placeholder_msg
                .tags
                .0
                .keys()
                .any(|k| k.starts_with("reply-parent-"))
        );
        let parsed = PrivmsgMessage::try_from(placeholder_msg).unwrap();
        assert!(parsed.reply_parent.is_none());
    }

    #[test]
    fn redact_thread_parent_only_preserves_immediate_parent() {
        let cache = IgnoredUsers::new([("77".to_owned(), Some("rootuser".to_owned()))]);
        let mut msg = sample_reply_privmsg(
            "reply-parent-display-name=Normal;reply-parent-msg-body=hello;reply-parent-msg-id=111;reply-parent-user-id=55;reply-parent-user-login=normal;reply-thread-parent-display-name=RootUser;reply-thread-parent-msg-id=000;reply-thread-parent-user-id=77;reply-thread-parent-user-login=rootuser;",
        );
        let snap = cache.read();
        assert!(redact_ignored_reply_tags(&mut msg, &snap));
        assert!(msg.tags.0.contains_key("reply-parent-msg-id"));
        assert!(msg.tags.0.contains_key("reply-parent-msg-body"));
        assert!(
            !msg.tags
                .0
                .keys()
                .any(|k| k.starts_with("reply-thread-parent-"))
        );

        let parsed = PrivmsgMessage::try_from(msg).unwrap();
        assert!(parsed.reply_parent.is_some());
    }

    #[test]
    fn redact_reply_tags_leaves_non_ignored_reply_untouched() {
        let cache = IgnoredUsers::new([("42".to_owned(), Some("ignoreduser".to_owned()))]);
        let mut msg = sample_reply_privmsg(
            "reply-parent-display-name=Normal;reply-parent-msg-body=hello;reply-parent-msg-id=111;reply-parent-user-id=55;reply-parent-user-login=normal;",
        );
        let original = msg.clone();
        let snap = cache.read();
        assert!(!redact_ignored_reply_tags(&mut msg, &snap));
        assert_eq!(msg, original);
    }
}
