use crate::db::StoredMessage;
use crate::ignored_users::{
    IgnoredUsers, IgnoredUsersSnapshot, redact_ignored_reply_tags,
    strip_redacted_or_ignored_reply_tags,
};
use crate::web::get_recent_messages::{GetRecentMessagesQueryOptions, RedactedMessagesMode};
use chrono::{DateTime, Utc};
use humantime::format_duration;
use itertools::Itertools;
use std::convert::TryFrom;
use std::{collections::HashSet, sync::LazyLock};
use twitch_irc::message::{
    AsRawIRC, ClearChatAction, ClearMsgMessage, IRCMessage, IRCPrefix, IRCTags, NoticeMessage,
    ServerMessage,
};

#[derive(Debug)]
enum FrameContent {
    Message(Box<ServerMessage>),
    Tombstone { channel_login: String },
}

#[derive(Debug)]
struct ContainerFrame {
    /// The original message that was received from IRC, or a PII-free tombstone.
    content: FrameContent,

    /// Time when the recent-messages service received this message. Gets converted
    /// to `rm-received-ts` on export
    time_received: DateTime<Utc>,

    /// Whether this message is marked "deleted" due to a `CLEARCHAT` or `CLEARMSG` message.
    /// Gets converted to `rm-deleted=1` on export.
    deleted_by_moderation: bool,
}

impl ContainerFrame {
    fn export(self, options: &GetRecentMessagesQueryOptions) -> Option<String> {
        if options.hide_moderated_messages && self.deleted_by_moderation {
            return None;
        }

        let mut message_to_export = match self.content {
            FrameContent::Tombstone { channel_login } => match options.redacted_messages {
                RedactedMessagesMode::Omit => return None,
                RedactedMessagesMode::Notice => {
                    let mut tags = IRCTags::new();
                    tags.0.insert("msg-id".to_owned(), "rm-redacted".to_owned());

                    IRCMessage::new(
                        tags,
                        Some(IRCPrefix::HostOnly {
                            host: "tmi.twitch.tv".to_owned(),
                        }),
                        "NOTICE".to_owned(),
                        vec![
                            format!("#{channel_login}"),
                            "A message is not shown here because the sender chose to keep their messages out of chat history."
                                .to_owned(),
                        ],
                    )
                }
            },
            FrameContent::Message(original_message) => {
                let original_message = *original_message;
                if options.hide_moderation_messages
                    && matches!(
                        original_message,
                        ServerMessage::ClearChat(_) | ServerMessage::ClearMsg(_)
                    )
                {
                    return None;
                }

                if options.clearchat_to_notice {
                    if let ServerMessage::ClearChat(clearchat_msg) = original_message {
                        let (message, extra_tag) = match clearchat_msg.action {
                            ClearChatAction::ChatCleared => (
                                "Chat has been cleared by a moderator.".to_owned(),
                                "rm-clearchat".to_owned(),
                            ),
                            ClearChatAction::UserTimedOut {
                                user_login,
                                timeout_length,
                                ..
                            } => (
                                format!(
                                    "{} has been timed out for {}.",
                                    user_login,
                                    format_duration(timeout_length)
                                ),
                                "rm-timeout".to_owned(),
                            ),
                            ClearChatAction::UserBanned { user_login, .. } => (
                                format!("{user_login} has been permanently banned."),
                                "rm-permaban".to_owned(),
                            ),
                        };

                        let mut tags = IRCTags::new();
                        // @msg-id=rm-clearchat/rm-timeout/rm-permaban
                        tags.0.insert("msg-id".to_owned(), extra_tag);

                        // @msg-id=rm-timeout :tmi.twitch.tv NOTICE #channel :a_bad_user has been timed out for 5m 2s.
                        IRCMessage::new(
                            tags,
                            Some(IRCPrefix::HostOnly {
                                host: "tmi.twitch.tv".to_owned(),
                            }),
                            "NOTICE".to_owned(),
                            vec![format!("#{}", clearchat_msg.channel_login), message],
                        )
                    } else {
                        IRCMessage::from(original_message)
                    }
                } else {
                    IRCMessage::from(original_message)
                }
            }
        };

        // Add historical=1
        message_to_export
            .tags
            .0
            .insert("historical".to_owned(), "1".to_owned());
        // Add rm-received-ts=<timestamp>
        message_to_export.tags.0.insert(
            "rm-received-ts".to_owned(),
            self.time_received.timestamp_millis().to_string(),
        );

        // Add rm-deleted=1 if needed
        if self.deleted_by_moderation {
            message_to_export
                .tags
                .0
                .insert("rm-deleted".to_owned(), "1".to_owned());
        }

        Some(message_to_export.as_raw_irc())
    }
}

struct MessageContainer<'a> {
    channel_login: &'a str,
    ignored_users: &'a IgnoredUsersSnapshot<'a>,
    redacted_message_ids: HashSet<String>,
    options: GetRecentMessagesQueryOptions,
    frames: Vec<ContainerFrame>,
}

static IGNORED_NOTICE_IDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    [
        "no_permission",
        "host_on",
        "host_off",
        "host_target_went_offline",
        "msg_channel_suspended",
    ]
    .into_iter()
    .collect()
});

impl MessageContainer<'_> {
    fn push_tombstone(&mut self, time_received: DateTime<Utc>) {
        self.frames.push(ContainerFrame {
            content: FrameContent::Tombstone {
                channel_login: self.channel_login.to_owned(),
            },
            time_received,
            deleted_by_moderation: false,
        });
    }

    pub fn append_stored_msg(&mut self, message: &StoredMessage) {
        let Some(raw_source) = message.message_source.as_deref() else {
            self.push_tombstone(message.time_received);
            return;
        };

        // parse the retrieved source back into a struct
        // TODO: remove these unwraps (skip invalid stuff)
        let mut server_message =
            ServerMessage::try_from(IRCMessage::parse(raw_source).unwrap()).unwrap();

        // we export PRIVMSG, CLEARCHAT, CLEARMSG, USERNOTICE, NOTICE and ROOMSTATE
        if !matches!(
            server_message,
            ServerMessage::Privmsg(_)
                | ServerMessage::ClearChat(_)
                | ServerMessage::ClearMsg(_)
                | ServerMessage::UserNotice(_)
                | ServerMessage::Notice(_)
                | ServerMessage::RoomState(_)
        ) {
            return;
        }

        // Retroactively redact messages stored before the sender opted out
        match &mut server_message {
            ServerMessage::Privmsg(msg) => {
                if self.ignored_users.is_user_id_ignored(&msg.sender.id) {
                    self.redacted_message_ids.insert(msg.message_id.clone());
                    self.push_tombstone(message.time_received);
                    return;
                }
                match self.options.redacted_messages {
                    RedactedMessagesMode::Notice => {
                        redact_ignored_reply_tags(&mut msg.source, self.ignored_users);
                    }
                    RedactedMessagesMode::Omit => {
                        strip_redacted_or_ignored_reply_tags(&mut msg.source, self.ignored_users);
                    }
                }
            }
            ServerMessage::UserNotice(msg) => {
                if self.ignored_users.is_user_id_ignored(&msg.sender.id) {
                    self.redacted_message_ids.insert(msg.message_id.clone());
                    self.push_tombstone(message.time_received);
                    return;
                }
            }
            ServerMessage::ClearChat(clearchat_msg) => match &clearchat_msg.action {
                ClearChatAction::UserTimedOut { user_id, .. }
                | ClearChatAction::UserBanned { user_id, .. }
                    if self.ignored_users.is_user_id_ignored(user_id) =>
                {
                    return;
                }
                _ => {}
            },
            // Check cached login in addition to `redacted_message_ids` because CLEARMSG
            // has no `user-id` tag, and the original message may already be a NULL tombstone
            // or fall outside this query's window.
            ServerMessage::ClearMsg(clearmsg)
                if self.redacted_message_ids.contains(&clearmsg.message_id)
                    || self
                        .ignored_users
                        .is_user_login_ignored(&clearmsg.sender_login) =>
            {
                return;
            }
            _ => {}
        }

        // apply `deleted_by_moderation` flag
        match &server_message {
            ServerMessage::ClearChat(clearchat_msg) => match &clearchat_msg.action {
                ClearChatAction::ChatCleared => {
                    self.frames
                        .iter_mut()
                        .for_each(|frame| frame.deleted_by_moderation = true);
                }
                ClearChatAction::UserTimedOut { user_id, .. }
                | ClearChatAction::UserBanned { user_id, .. } => {
                    self.frames
                        .iter_mut()
                        .filter(|frame| match &frame.content {
                            FrameContent::Message(msg) => match msg.as_ref() {
                                ServerMessage::Privmsg(msg) => &msg.sender.id == user_id,
                                ServerMessage::UserNotice(msg) => &msg.sender.id == user_id,
                                _ => false,
                            },
                            FrameContent::Tombstone { .. } => false,
                        })
                        .for_each(|frame| frame.deleted_by_moderation = true);
                }
            },
            ServerMessage::ClearMsg(ClearMsgMessage { message_id, .. }) => {
                self.frames
                    .iter_mut()
                    .filter(|frame| match &frame.content {
                        FrameContent::Message(msg) => match msg.as_ref() {
                            ServerMessage::Privmsg(msg) => &msg.message_id == message_id,
                            ServerMessage::UserNotice(msg) => &msg.message_id == message_id,
                            _ => false,
                        },
                        FrameContent::Tombstone { .. } => false,
                    })
                    .for_each(|frame| frame.deleted_by_moderation = true);
            }
            ServerMessage::Notice(NoticeMessage {
                message_id: Some(message_id),
                ..
            }) if IGNORED_NOTICE_IDS.contains(&message_id.as_str()) => {
                // Don't export ignored NOTICE types
                return;
            }
            _ => {}
        }

        // rest of the options are handled during the `export()` call

        let frame = ContainerFrame {
            content: FrameContent::Message(Box::new(server_message)),
            time_received: message.time_received,
            deleted_by_moderation: false,
        };
        self.frames.push(frame);
    }

    pub fn export(self) -> Vec<String> {
        let MessageContainer {
            frames, options, ..
        } = self;
        frames
            .into_iter()
            .filter_map(|frame| frame.export(&options))
            .collect_vec()
    }
}

/// Processes the stored message and applies the options specified by `options`.
pub fn export_stored_messages(
    channel_login: &str,
    stored_messages: Vec<StoredMessage>,
    options: GetRecentMessagesQueryOptions,
    ignored_users: &IgnoredUsers,
) -> Vec<String> {
    let ignored_snapshot = ignored_users.read();
    let mut container = MessageContainer {
        channel_login,
        ignored_users: &ignored_snapshot,
        redacted_message_ids: HashSet::new(),
        options,
        frames: vec![],
    };

    for stored_message in stored_messages {
        container.append_stored_msg(&stored_message);
    }

    container.export()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn ts(ms: i64) -> DateTime<Utc> {
        Utc.timestamp_millis_opt(ms).unwrap()
    }

    fn stored(ms: i64, raw: Option<&str>) -> StoredMessage {
        StoredMessage {
            time_received: ts(ms),
            message_source: raw.map(str::to_owned),
        }
    }

    #[test]
    fn tombstone_exports_as_notice_by_default_and_omits_when_configured() {
        let ignored = IgnoredUsers::default();
        let messages = vec![stored(1_700_000_000_123, None)];

        let notice_out = export_stored_messages(
            "randers",
            messages.clone(),
            GetRecentMessagesQueryOptions::default(),
            &ignored,
        );
        assert_eq!(notice_out.len(), 1);
        let parsed = IRCMessage::parse(&notice_out[0]).unwrap();
        assert_eq!(parsed.command, "NOTICE");
        assert_eq!(
            parsed.prefix,
            Some(IRCPrefix::HostOnly {
                host: "tmi.twitch.tv".to_owned()
            })
        );
        assert_eq!(
            parsed.tags.0.get("msg-id").map(String::as_str),
            Some("rm-redacted")
        );
        assert_eq!(
            parsed.tags.0.get("historical").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            parsed.tags.0.get("rm-received-ts").map(String::as_str),
            Some("1700000000123")
        );
        assert_eq!(parsed.tags.0.get("rm-deleted"), None);
        assert_eq!(parsed.params[0], "#randers");
        assert_eq!(
            parsed.params[1],
            "A message is not shown here because the sender chose to keep their messages out of chat history."
        );

        let omit_opts = GetRecentMessagesQueryOptions {
            redacted_messages: RedactedMessagesMode::Omit,
            ..Default::default()
        };
        assert_eq!(
            export_stored_messages("randers", messages, omit_opts, &ignored),
            Vec::<String>::new()
        );
    }

    #[test]
    fn retroactive_opt_out_redacts_messages_and_suppresses_moderation_events() {
        let ignored = IgnoredUsers::new([("42".to_owned(), Some("secretuser".to_owned()))]);
        let messages = vec![
            stored(
                1_700_000_000_100,
                Some(
                    "@badge-info=;badges=;color=;display-name=SecretUser;emotes=;flags=;id=msg-1;mod=0;room-id=100;subscriber=0;tmi-sent-ts=1700000000000;turbo=0;user-id=42;user-type= :secretuser!secretuser@secretuser.tmi.twitch.tv PRIVMSG #chan :secret msg",
                ),
            ),
            stored(
                1_700_000_000_200,
                Some(
                    "@badge-info=;badges=;color=;display-name=SecretUser;emotes=;flags=;id=un-1;login=secretuser;mod=0;msg-id=resub;msg-param-cumulative-months=5;msg-param-months=0;msg-param-should-share-streak=0;msg-param-sub-plan-name=Sub;msg-param-sub-plan=1000;room-id=100;subscriber=1;system-msg=SecretUser\\ssubscribed;tmi-sent-ts=1700000000150;turbo=0;user-id=42;user-type= :tmi.twitch.tv USERNOTICE #chan :secret resub",
                ),
            ),
            stored(
                1_700_000_000_300,
                Some(
                    "@login=oldlogin;room-id=;target-msg-id=msg-1;tmi-sent-ts=1700000000250 :tmi.twitch.tv CLEARMSG #chan :secret msg",
                ),
            ),
            stored(
                1_700_000_000_400,
                Some(
                    "@ban-duration=60;room-id=100;target-user-id=42;tmi-sent-ts=1700000000350 :tmi.twitch.tv CLEARCHAT #chan :secretuser",
                ),
            ),
        ];

        let notice_out = export_stored_messages(
            "chan",
            messages.clone(),
            GetRecentMessagesQueryOptions::default(),
            &ignored,
        );
        assert_eq!(notice_out.len(), 2);
        for line in &notice_out {
            assert!(!line.contains("secret"));
            assert!(!line.contains("SecretUser"));
            assert!(!line.contains("42"));
            let parsed = IRCMessage::parse(line).unwrap();
            assert_eq!(parsed.command, "NOTICE");
            assert_eq!(
                parsed.tags.0.get("msg-id").map(String::as_str),
                Some("rm-redacted")
            );
        }

        let omit_opts = GetRecentMessagesQueryOptions {
            redacted_messages: RedactedMessagesMode::Omit,
            ..Default::default()
        };
        assert_eq!(
            export_stored_messages("chan", messages, omit_opts, &ignored),
            Vec::<String>::new()
        );
    }

    #[test]
    fn retroactive_reply_uses_placeholder_in_notice_and_strips_in_omit() {
        let ignored = IgnoredUsers::new([("42".to_owned(), Some("secretuser".to_owned()))]);
        let messages = vec![stored(
            1_700_000_000_100,
            Some(
                "@badge-info=;badges=;color=;display-name=Other;emotes=;flags=;id=msg-2;mod=0;reply-parent-display-name=SecretUser;reply-parent-msg-body=secret;reply-parent-msg-id=msg-1;reply-parent-user-id=42;reply-parent-user-login=secretuser;room-id=100;subscriber=0;tmi-sent-ts=1700000000000;turbo=0;user-id=99;user-type= :other!other@other.tmi.twitch.tv PRIVMSG #chan :@someone ok",
            ),
        )];

        let notice_out = export_stored_messages(
            "chan",
            messages.clone(),
            GetRecentMessagesQueryOptions::default(),
            &ignored,
        );
        assert_eq!(notice_out.len(), 1);
        assert!(!notice_out[0].contains("secret"));
        assert!(!notice_out[0].contains("SecretUser"));
        let parsed = ServerMessage::try_from(IRCMessage::parse(&notice_out[0]).unwrap()).unwrap();
        match parsed {
            ServerMessage::Privmsg(privmsg) => {
                let parent = privmsg.reply_parent.expect("placeholder reply parent");
                assert_eq!(parent.message_id, "rm-redacted-msg-2");
                assert_eq!(parent.reply_parent_user.id, "0");
                assert_eq!(parent.reply_parent_user.login, "private-user");
                assert_eq!(parent.reply_parent_user.name, "private-user");
                assert_eq!(
                    parent.message_text,
                    "Message not shown (sender keeps messages out of chat history)."
                );
            }
            other => panic!("unexpected server message: {other:?}"),
        }

        let omit_opts = GetRecentMessagesQueryOptions {
            redacted_messages: RedactedMessagesMode::Omit,
            ..Default::default()
        };
        let omit_out = export_stored_messages("chan", messages, omit_opts, &ignored);
        assert_eq!(omit_out.len(), 1);
        assert!(!omit_out[0].contains("reply-parent-"));
        let parsed = ServerMessage::try_from(IRCMessage::parse(&omit_out[0]).unwrap()).unwrap();
        assert!(matches!(parsed, ServerMessage::Privmsg(p) if p.reply_parent.is_none()));
    }

    #[test]
    fn ingest_redacted_reply_keeps_placeholder_in_notice_and_strips_in_omit() {
        let ignored = IgnoredUsers::default();
        let messages = vec![stored(
            1_700_000_000_100,
            Some(
                "@badge-info=;badges=;color=;display-name=Other;emotes=;flags=;id=msg-2;mod=0;reply-parent-display-name=private-user;reply-parent-msg-body=Message\\snot\\sshown\\s(sender\\skeeps\\smessages\\sout\\sof\\schat\\shistory).;reply-parent-msg-id=rm-redacted-msg-2;reply-parent-user-id=0;reply-parent-user-login=private-user;room-id=100;subscriber=0;tmi-sent-ts=1700000000000;turbo=0;user-id=99;user-type= :other!other@other.tmi.twitch.tv PRIVMSG #chan :@someone ok",
            ),
        )];

        let notice_out = export_stored_messages(
            "chan",
            messages.clone(),
            GetRecentMessagesQueryOptions::default(),
            &ignored,
        );
        assert_eq!(notice_out.len(), 1);
        let parsed = ServerMessage::try_from(IRCMessage::parse(&notice_out[0]).unwrap()).unwrap();
        assert!(matches!(parsed, ServerMessage::Privmsg(p) if p.reply_parent.is_some()));

        let omit_opts = GetRecentMessagesQueryOptions {
            redacted_messages: RedactedMessagesMode::Omit,
            ..Default::default()
        };
        let omit_out = export_stored_messages("chan", messages, omit_opts, &ignored);
        assert_eq!(omit_out.len(), 1);
        assert!(!omit_out[0].contains("reply-parent-"));
        let parsed = ServerMessage::try_from(IRCMessage::parse(&omit_out[0]).unwrap()).unwrap();
        assert!(matches!(parsed, ServerMessage::Privmsg(p) if p.reply_parent.is_none()));
    }

    #[test]
    fn chat_cleared_marks_tombstone_deleted_and_hide_moderated_hides_it() {
        let ignored = IgnoredUsers::default();
        let messages = vec![
            stored(1_700_000_000_100, None),
            stored(
                1_700_000_000_200,
                Some("@room-id=100;tmi-sent-ts=1700000000200 :tmi.twitch.tv CLEARCHAT #chan"),
            ),
        ];

        let out = export_stored_messages(
            "chan",
            messages.clone(),
            GetRecentMessagesQueryOptions::default(),
            &ignored,
        );
        assert_eq!(out.len(), 2);
        let parsed = IRCMessage::parse(&out[0]).unwrap();
        assert_eq!(
            parsed.tags.0.get("msg-id").map(String::as_str),
            Some("rm-redacted")
        );
        assert_eq!(
            parsed.tags.0.get("rm-deleted").map(String::as_str),
            Some("1")
        );

        let hidden_opts = GetRecentMessagesQueryOptions {
            hide_moderated_messages: true,
            ..Default::default()
        };
        let hidden_out = export_stored_messages("chan", messages, hidden_opts, &ignored);
        assert_eq!(hidden_out.len(), 1);
        assert_eq!(
            IRCMessage::parse(&hidden_out[0]).unwrap().command,
            "CLEARCHAT"
        );
    }
}
