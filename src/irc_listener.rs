use std::sync::LazyLock;

use crate::config::Config;
use crate::db::DataStorage;
use crate::ignored_users::{IgnoredUsers, ObservedLoginAction, redact_ignored_reply_tags};
use chrono::Utc;
use chrono::prelude::*;
use prometheus::{
    Histogram, IntCounter, exponential_buckets, register_histogram, register_int_counter,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use twitch_irc::login::StaticLoginCredentials;
use twitch_irc::message::{AsRawIRC, ClearChatAction, ServerMessage};
use twitch_irc::{ClientConfig, SecureTCPTransport, TwitchIRCClient};

static MESSAGES_REDACTED_ON_INGEST: LazyLock<IntCounter> = LazyLock::new(|| {
    register_int_counter!(
        "recentmessages_messages_redacted_on_ingest",
        "Number of incoming messages redacted into tombstones or dropped because the user is ignored"
    )
    .unwrap()
});

static INTERNAL_FORWARD_TIME_TAKEN: LazyLock<Histogram> = LazyLock::new(|| {
    register_histogram!(
        "recentmessages_irc_forwarder_internal_forward_message_time_taken_seconds",
        "Time taken to add a message to the internal channel, this amount will climb if the system is overloaded"
    )
    .unwrap()
});
static STORE_CHUNK_RUNS: LazyLock<IntCounter> = LazyLock::new(|| {
    register_int_counter!(
        "recentmessages_irc_forwarder_store_chunk_runs",
        "Number of runs the IRC forwarder has completed"
    )
    .unwrap()
});
static STORE_CHUNK_ERRORS: LazyLock<IntCounter> = LazyLock::new(|| {
    register_int_counter!(
        "recentmessages_irc_forwarder_store_chunk_errors",
        "Number of times a chunk could not be appended to the database successfully"
    )
    .unwrap()
});
static STORE_CHUNK_TIME_TAKEN: LazyLock<Histogram> = LazyLock::new(|| {
    register_histogram!(
        "recentmessages_irc_forwarder_store_chunk_time_taken_seconds",
        "Time taken to forward individual chunks of messages to the database"
    )
    .unwrap()
});
static SET_WANTED_CHANNELS_TIME_TAKEN: LazyLock<Histogram> = LazyLock::new(|| {
    // 100 exponential buckets from 0.1 ms to 120 s (~15% step between adjacent buckets)
    // to give fine resolution for both fast post-optimization runs and slow 270k-channel runs.
    let smallest_bucket = 0.0001_f64;
    let largest_bucket = 120.0_f64;
    let num_buckets = 100_usize;
    let factor = (largest_bucket / smallest_bucket).powf(1.0 / ((num_buckets - 1) as f64));
    let buckets = exponential_buckets(smallest_bucket, factor, num_buckets).unwrap();

    register_histogram!(
        "recentmessages_irc_set_wanted_channels_time_taken_seconds",
        "Time taken to process set_wanted_channels on the IRC client",
        buckets
    )
    .unwrap()
});

#[derive(Debug, Clone)]
pub struct IrcListener {
    pub irc_client: TwitchIRCClient<SecureTCPTransport, StaticLoginCredentials>,
}

impl IrcListener {
    pub fn start(
        data_storage: &'static DataStorage,
        ignored_users: &'static IgnoredUsers,
        config: &'static Config,
        shutdown_signal: CancellationToken,
    ) -> (IrcListener, JoinHandle<()>, JoinHandle<()>, JoinHandle<()>) {
        let (incoming_messages, client) = TwitchIRCClient::new(ClientConfig {
            new_connection_every: config.irc.new_connection_every,
            ..ClientConfig::default()
        });

        let (forward_worker_join_handle, chunk_worker_join_handle) = IrcListener::run_forwarder(
            incoming_messages,
            data_storage,
            ignored_users,
            config,
            shutdown_signal.clone(),
        );

        let channel_jp_join_handle = tokio::spawn(IrcListener::run_channel_join_parter(
            client.clone(),
            config,
            data_storage,
            shutdown_signal,
        ));

        (
            IrcListener { irc_client: client },
            forward_worker_join_handle,
            chunk_worker_join_handle,
            channel_jp_join_handle,
        )
    }

    fn run_forwarder(
        mut incoming_messages: mpsc::UnboundedReceiver<ServerMessage>,
        data_storage: &'static DataStorage,
        ignored_users: &'static IgnoredUsers,
        config: &'static Config,
        shutdown_signal: CancellationToken,
    ) -> (JoinHandle<()>, JoinHandle<()>) {
        let max_chunk_size = 10000;

        let smallest_bucket = 1f64;
        let largest_bucket = max_chunk_size as f64;
        let num_buckets = 100usize;
        // math :) this formula is the result of "solve s*x^b = l for x"
        // where s=smallest_bucket, x=factor, b=num_buckets, l=largest_bucket
        let factor = (largest_bucket / smallest_bucket).powf(1f64 / (num_buckets as f64));

        let buckets = exponential_buckets(smallest_bucket, factor, num_buckets).unwrap();

        let store_chunk_chunk_size = register_histogram!(
            "recentmessages_irc_forwarder_store_chunk_chunk_size",
            "Number of messages per individual chunk of messages forwarded to the database",
            buckets
        )
        .unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();

        let forward_worker = async move {
            let tx = tx.clone();
            while let Some(message) = incoming_messages.recv().await {
                let timer = INTERNAL_FORWARD_TIME_TAKEN.start_timer();
                let (action, login_action) = prepare_message_for_storage(message, ignored_users);
                if login_action != ObservedLoginAction::NoChange {
                    tokio::spawn(async move {
                        if let Err(e) = data_storage
                            .apply_observed_login_action(&login_action)
                            .await
                        {
                            tracing::error!("Failed to reconcile ignored user login in DB: {}", e);
                        }
                    });
                }
                match action {
                    IngestAction::Store {
                        channel_login,
                        message_source,
                        redacted,
                    } => {
                        if redacted {
                            MESSAGES_REDACTED_ON_INGEST.inc();
                        }
                        // trunc_subsecs(3): Truncates now() to millisecond precision (=3 digits subsecond precision).
                        // This prevents problems later when we filter by ?since= and ?before=,
                        // Where the hidden sub-millisecond precision in the database would cause
                        // surprising behaviour.

                        // For example: If a message is stored in the database at millisecond-timestamp 1701718211635.613
                        // (notice the hidden .613 precision, which won't get exported in the @rm-received-ts tag), The user
                        // could request ?since=1701718211635, where we would expect the message to NOT be returned.
                        // However, because the value stored in the database is actually larger in the microseconds
                        // precision, we get unexpected/surprising behaviour.

                        // Doing the truncating here is easier than doing it later during the query/filtering,
                        // since the database index cannot be used when filtering by the truncated timestamp.
                        let timestamp_truncated_to_milliseconds = Utc::now().trunc_subsecs(3);
                        tx.send((
                            channel_login,
                            timestamp_truncated_to_milliseconds,
                            message_source,
                        ))
                        .ok();
                        timer.observe_duration();
                    }
                    IngestAction::Drop { redacted } => {
                        if redacted {
                            MESSAGES_REDACTED_ON_INGEST.inc();
                        }
                        timer.observe_duration();
                    }
                }
            }
        };

        let chunk_worker = async move {
            loop {
                let mut chunk = Vec::<_>::with_capacity(max_chunk_size);
                while let Ok(message) = rx.try_recv() {
                    chunk.push(message);
                    if chunk.len() >= max_chunk_size {
                        break;
                    }
                }
                if chunk.len() < max_chunk_size {
                    tokio::time::sleep(config.irc.forwarder_run_every).await;
                }
                store_chunk_chunk_size.observe(chunk.len() as f64);
                if chunk.is_empty() {
                    continue;
                }

                tokio::spawn(async move {
                    let timer = STORE_CHUNK_TIME_TAKEN.start_timer();
                    let res = data_storage.append_messages(&chunk).await;
                    timer.observe_duration();

                    if let Err(e) = res {
                        tracing::error!("Failed to append message to storage: {}", e);
                        STORE_CHUNK_ERRORS.inc();
                    }
                    STORE_CHUNK_RUNS.inc();
                });
            }
        };

        let shutdown_signal_1 = shutdown_signal.clone();
        let forward_worker_join_handle = tokio::spawn(async move {
            tokio::select! {
                () = forward_worker => {
                    assert!(shutdown_signal_1.is_cancelled(), "forward worker should never end");
                },
                () = shutdown_signal_1.cancelled() => {}
            }
        });

        let chunk_worker_join_handle = tokio::spawn(async move {
            tokio::select! {
                () = chunk_worker => {
                    assert!(shutdown_signal.is_cancelled(), "chunk worker should never end");
                },
                () = shutdown_signal.cancelled() => {}
            }
        });

        (forward_worker_join_handle, chunk_worker_join_handle)
    }

    /// Start background loop to vacuum/part channels that are not used.
    pub async fn run_channel_join_parter(
        irc_client: TwitchIRCClient<SecureTCPTransport, StaticLoginCredentials>,
        config: &'static Config,
        data_storage: &'static DataStorage,
        shutdown_signal: CancellationToken,
    ) {
        let mut check_interval = tokio::time::interval(config.app.vacuum_channels_every);

        let worker = async move {
            loop {
                check_interval.tick().await;

                let res = data_storage
                    .get_channel_logins_to_join(config.app.channels_expire_after)
                    .await;
                let channels = match res {
                    Ok(channels_to_part) => channels_to_part,
                    Err(e) => {
                        tracing::error!(
                            "Failed to query the DB for a list of channels that should be joined. This iteration will be skipped. Cause: {}",
                            e
                        );
                        continue;
                    }
                };

                tracing::info!(
                    "Checked database for channels that should be joined, now at {} channels",
                    channels.len()
                );
                let timer = SET_WANTED_CHANNELS_TIME_TAKEN.start_timer();
                irc_client.set_wanted_channels(channels).unwrap();
                // `set_wanted_channels` only validates logins and enqueues a command onto the IRC
                // client's FIFO event loop. Awaiting `get_channel_status` right after acts as a barrier
                // so the timer measures the full processing time inside `twitch-irc`.
                let _ = irc_client.get_channel_status(String::new()).await;
                timer.observe_duration();
            }
        };

        tokio::select! {
            _ = worker => {},
            () = shutdown_signal.cancelled() => {}
        }
    }

    pub fn join_if_needed(&self, channel_login: String) {
        // the twitch_irc crate only does a JOIN if necessary
        self.irc_client.join(channel_login).unwrap();
    }

    pub async fn is_join_confirmed(&self, channel_login: String) -> bool {
        self.irc_client.get_channel_status(channel_login).await == (true, true)
    }
}

trait ServerMessageExt {
    /// Get the channel login if this message was sent to a channel.
    fn channel_login(&self) -> Option<&str>;
}

impl ServerMessageExt for ServerMessage {
    fn channel_login(&self) -> Option<&str> {
        match self {
            ServerMessage::ClearChat(m) => Some(&m.channel_login),
            ServerMessage::ClearMsg(m) => Some(&m.channel_login),
            ServerMessage::Join(m) => Some(&m.channel_login),
            ServerMessage::Notice(m) => m.channel_login.as_deref(),
            ServerMessage::Part(m) => Some(&m.channel_login),
            ServerMessage::Privmsg(m) => Some(&m.channel_login),
            ServerMessage::RoomState(m) => Some(&m.channel_login),
            ServerMessage::UserNotice(m) => Some(&m.channel_login),
            ServerMessage::UserState(m) => Some(&m.channel_login),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum IngestAction {
    Store {
        channel_login: String,
        message_source: Option<String>,
        redacted: bool,
    },
    Drop {
        redacted: bool,
    },
}

fn prepare_message_for_storage(
    message: ServerMessage,
    ignored_users: &IgnoredUsers,
) -> (IngestAction, ObservedLoginAction) {
    let Some(channel_login) = message.channel_login().map(str::to_owned) else {
        return (
            IngestAction::Drop { redacted: false },
            ObservedLoginAction::NoChange,
        );
    };

    // Reconcile authoritative (user_id, user_login) pairs before taking the read lock
    // so stale logins are cleared and renamed ignored users are updated immediately.
    let login_action = match &message {
        ServerMessage::Privmsg(msg) => {
            ignored_users.observe_user_login(&msg.sender.id, &msg.sender.login)
        }
        ServerMessage::UserNotice(msg) => {
            ignored_users.observe_user_login(&msg.sender.id, &msg.sender.login)
        }
        ServerMessage::ClearChat(msg) => match &msg.action {
            ClearChatAction::UserTimedOut {
                user_id,
                user_login,
                ..
            }
            | ClearChatAction::UserBanned {
                user_id,
                user_login,
            } => ignored_users.observe_user_login(user_id, user_login),
            ClearChatAction::ChatCleared => ObservedLoginAction::NoChange,
        },
        _ => ObservedLoginAction::NoChange,
    };

    let ignored = ignored_users.read();
    let action = match message {
        ServerMessage::Privmsg(mut msg) => {
            if ignored.is_user_id_ignored(&msg.sender.id) {
                IngestAction::Store {
                    channel_login,
                    message_source: None,
                    redacted: true,
                }
            } else {
                redact_ignored_reply_tags(&mut msg.source, &ignored);
                IngestAction::Store {
                    channel_login,
                    message_source: Some(msg.source.as_raw_irc()),
                    redacted: false,
                }
            }
        }
        ServerMessage::UserNotice(msg) => {
            if ignored.is_user_id_ignored(&msg.sender.id) {
                IngestAction::Store {
                    channel_login,
                    message_source: None,
                    redacted: true,
                }
            } else {
                IngestAction::Store {
                    channel_login,
                    message_source: Some(msg.source.as_raw_irc()),
                    redacted: false,
                }
            }
        }
        ServerMessage::ClearChat(msg) => {
            let target_ignored = match &msg.action {
                ClearChatAction::UserTimedOut { user_id, .. }
                | ClearChatAction::UserBanned { user_id, .. } => {
                    ignored.is_user_id_ignored(user_id)
                }
                ClearChatAction::ChatCleared => false,
            };
            if target_ignored {
                IngestAction::Drop { redacted: true }
            } else {
                IngestAction::Store {
                    channel_login,
                    message_source: Some(msg.source.as_raw_irc()),
                    redacted: false,
                }
            }
        }
        ServerMessage::ClearMsg(msg) => {
            // CLEARMSG omits `user-id` in Twitch IRC while still carrying `login` and the
            // full deleted message text, so we match against cached lowercase `user_login`.
            if ignored.is_user_login_ignored(&msg.sender_login) {
                IngestAction::Drop { redacted: true }
            } else {
                IngestAction::Store {
                    channel_login,
                    message_source: Some(msg.source.as_raw_irc()),
                    redacted: false,
                }
            }
        }
        other => IngestAction::Store {
            channel_login,
            message_source: Some(other.source().as_raw_irc()),
            redacted: false,
        },
    };
    (action, login_action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::TryFrom;
    use twitch_irc::message::IRCMessage;

    fn parse_server_msg(raw: &str) -> ServerMessage {
        ServerMessage::try_from(IRCMessage::parse(raw).unwrap()).unwrap()
    }

    #[test]
    fn ignored_privmsg_becomes_null_tombstone() {
        let ignored = IgnoredUsers::new([("42".to_owned(), Some("secretuser".to_owned()))]);
        let msg = parse_server_msg(
            "@badge-info=;badges=;color=;display-name=SecretUser;emotes=;flags=;id=msg-1;mod=0;room-id=100;subscriber=0;tmi-sent-ts=1700000000000;turbo=0;user-id=42;user-type= :secretuser!secretuser@secretuser.tmi.twitch.tv PRIVMSG #chan :private text",
        );

        assert_eq!(
            prepare_message_for_storage(msg, &ignored),
            (
                IngestAction::Store {
                    channel_login: "chan".to_owned(),
                    message_source: None,
                    redacted: true,
                },
                ObservedLoginAction::NoChange,
            )
        );
    }

    #[test]
    fn ignored_usernotice_becomes_null_tombstone() {
        let ignored = IgnoredUsers::new([("42".to_owned(), Some("secretuser".to_owned()))]);
        let msg = parse_server_msg(
            "@badge-info=;badges=;color=;display-name=SecretUser;emotes=;flags=;id=un-1;login=secretuser;mod=0;msg-id=resub;msg-param-cumulative-months=5;msg-param-months=0;msg-param-should-share-streak=0;msg-param-sub-plan-name=Sub;msg-param-sub-plan=1000;room-id=100;subscriber=1;system-msg=SecretUser\\ssubscribed;tmi-sent-ts=1700000000000;turbo=0;user-id=42;user-type= :tmi.twitch.tv USERNOTICE #chan :hi",
        );

        assert_eq!(
            prepare_message_for_storage(msg, &ignored),
            (
                IngestAction::Store {
                    channel_login: "chan".to_owned(),
                    message_source: None,
                    redacted: true,
                },
                ObservedLoginAction::NoChange,
            )
        );
    }

    #[test]
    fn ignored_clearchat_targeted_dropped_chat_cleared_kept() {
        let ignored = IgnoredUsers::new([("42".to_owned(), Some("secretuser".to_owned()))]);

        let timeout = parse_server_msg(
            "@ban-duration=60;room-id=100;target-user-id=42;tmi-sent-ts=1700000000000 :tmi.twitch.tv CLEARCHAT #chan :secretuser",
        );
        assert_eq!(
            prepare_message_for_storage(timeout, &ignored),
            (
                IngestAction::Drop { redacted: true },
                ObservedLoginAction::NoChange,
            )
        );

        let ban = parse_server_msg(
            "@room-id=100;target-user-id=42;tmi-sent-ts=1700000000000 :tmi.twitch.tv CLEARCHAT #chan :secretuser",
        );
        assert_eq!(
            prepare_message_for_storage(ban, &ignored),
            (
                IngestAction::Drop { redacted: true },
                ObservedLoginAction::NoChange,
            )
        );

        let cleared = parse_server_msg(
            "@room-id=100;tmi-sent-ts=1700000000000 :tmi.twitch.tv CLEARCHAT #chan",
        );
        assert!(matches!(
            prepare_message_for_storage(cleared, &ignored),
            (
                IngestAction::Store {
                    message_source: Some(_),
                    redacted: false,
                    ..
                },
                ObservedLoginAction::NoChange,
            )
        ));
    }

    #[test]
    fn ignored_clearmsg_dropped() {
        let ignored = IgnoredUsers::new([("42".to_owned(), Some("secretuser".to_owned()))]);
        let clearmsg = parse_server_msg(
            "@login=SecretUser;room-id=;target-msg-id=msg-1;tmi-sent-ts=1700000000000 :tmi.twitch.tv CLEARMSG #chan :private text",
        );
        assert_eq!(
            prepare_message_for_storage(clearmsg, &ignored),
            (
                IngestAction::Drop { redacted: true },
                ObservedLoginAction::NoChange,
            )
        );
    }

    #[test]
    fn reply_to_ignored_user_redacts_reply_tags_on_ingest() {
        let ignored = IgnoredUsers::new([("42".to_owned(), Some("secretuser".to_owned()))]);
        let reply = parse_server_msg(
            "@badge-info=;badges=;color=;display-name=Other;emotes=;flags=;id=msg-2;mod=0;reply-parent-display-name=SecretUser;reply-parent-msg-body=secret;reply-parent-msg-id=msg-1;reply-parent-user-id=42;reply-parent-user-login=secretuser;room-id=100;subscriber=0;tmi-sent-ts=1700000000000;turbo=0;user-id=99;user-type= :other!other@other.tmi.twitch.tv PRIVMSG #chan :@someone ok",
        );

        let (action, login_action) = prepare_message_for_storage(reply, &ignored);
        assert_eq!(login_action, ObservedLoginAction::NoChange);
        match action {
            IngestAction::Store {
                channel_login,
                message_source: Some(raw),
                redacted: false,
            } => {
                assert_eq!(channel_login, "chan");
                assert!(!raw.contains("secret"));
                assert!(!raw.contains("SecretUser"));
                assert!(!raw.contains("=42"));
                assert!(!raw.contains("=msg-1"));
                let parsed = ServerMessage::try_from(IRCMessage::parse(&raw).unwrap()).unwrap();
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
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn normal_message_is_kept_unchanged() {
        let ignored = IgnoredUsers::new([("42".to_owned(), Some("secretuser".to_owned()))]);
        let raw = "@badge-info=;badges=;color=;display-name=Other;emotes=;flags=;id=msg-2;mod=0;room-id=100;subscriber=0;tmi-sent-ts=1700000000000;turbo=0;user-id=99;user-type= :other!other@other.tmi.twitch.tv PRIVMSG #chan :hello";
        let expected_irc = IRCMessage::parse(raw).unwrap();
        let msg = ServerMessage::try_from(expected_irc.clone()).unwrap();

        let (action, login_action) = prepare_message_for_storage(msg, &ignored);
        assert_eq!(login_action, ObservedLoginAction::NoChange);
        match action {
            IngestAction::Store {
                channel_login,
                message_source: Some(actual_raw),
                redacted: false,
            } => {
                assert_eq!(channel_login, "chan");
                assert_eq!(IRCMessage::parse(&actual_raw).unwrap(), expected_irc);
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn non_ignored_user_taking_login_clears_stale_entry_for_clearmsg() {
        let ignored = IgnoredUsers::new([("123".to_owned(), Some("bob".to_owned()))]);

        let new_bob_msg = parse_server_msg(
            "@badge-info=;badges=;color=;display-name=Bob;emotes=;flags=;id=msg-789;mod=0;room-id=100;subscriber=0;tmi-sent-ts=1700000000000;turbo=0;user-id=789;user-type= :bob!bob@bob.tmi.twitch.tv PRIVMSG #chan :hello",
        );
        let (action, login_action) = prepare_message_for_storage(new_bob_msg, &ignored);
        assert!(matches!(
            action,
            IngestAction::Store {
                message_source: Some(_),
                redacted: false,
                ..
            }
        ));
        assert_eq!(
            login_action,
            ObservedLoginAction::ClearedStaleLogin {
                cleared_user_id: "123".to_owned(),
                stale_login: "bob".to_owned(),
            }
        );

        let clearmsg = parse_server_msg(
            "@login=bob;room-id=;target-msg-id=msg-789;tmi-sent-ts=1700000000100 :tmi.twitch.tv CLEARMSG #chan :hello",
        );
        let (clearmsg_action, _) = prepare_message_for_storage(clearmsg, &ignored);
        assert!(matches!(
            clearmsg_action,
            IngestAction::Store {
                message_source: Some(_),
                redacted: false,
                ..
            }
        ));

        let old_owner_msg = parse_server_msg(
            "@badge-info=;badges=;color=;display-name=OldBob;emotes=;flags=;id=msg-123;mod=0;room-id=100;subscriber=0;tmi-sent-ts=1700000000200;turbo=0;user-id=123;user-type= :bob_renamed!bob_renamed@bob_renamed.tmi.twitch.tv PRIVMSG #chan :secret",
        );
        let (old_action, old_login_action) = prepare_message_for_storage(old_owner_msg, &ignored);
        assert_eq!(
            old_action,
            IngestAction::Store {
                channel_login: "chan".to_owned(),
                message_source: None,
                redacted: true,
            }
        );
        assert_eq!(
            old_login_action,
            ObservedLoginAction::UpdatedIgnoredUser {
                user_id: "123".to_owned(),
                new_login: "bob_renamed".to_owned(),
            }
        );
    }

    #[test]
    fn ignored_user_rename_updates_clearmsg_matching() {
        let ignored = IgnoredUsers::new([("123".to_owned(), Some("bob".to_owned()))]);

        let renamed_msg = parse_server_msg(
            "@badge-info=;badges=;color=;display-name=BobNew;emotes=;flags=;id=msg-123;mod=0;room-id=100;subscriber=0;tmi-sent-ts=1700000000000;turbo=0;user-id=123;user-type= :bob_new!bob_new@bob_new.tmi.twitch.tv PRIVMSG #chan :secret",
        );
        let (action, login_action) = prepare_message_for_storage(renamed_msg, &ignored);
        assert_eq!(
            action,
            IngestAction::Store {
                channel_login: "chan".to_owned(),
                message_source: None,
                redacted: true,
            }
        );
        assert_eq!(
            login_action,
            ObservedLoginAction::UpdatedIgnoredUser {
                user_id: "123".to_owned(),
                new_login: "bob_new".to_owned(),
            }
        );

        let clearmsg = parse_server_msg(
            "@login=bob_new;room-id=;target-msg-id=msg-123;tmi-sent-ts=1700000000100 :tmi.twitch.tv CLEARMSG #chan :secret",
        );
        let (clearmsg_action, _) = prepare_message_for_storage(clearmsg, &ignored);
        assert_eq!(clearmsg_action, IngestAction::Drop { redacted: true });
    }

    #[test]
    fn targeted_clearchat_for_new_owner_clears_stale_login() {
        let ignored = IgnoredUsers::new([("123".to_owned(), Some("bob".to_owned()))]);

        let timeout = parse_server_msg(
            "@ban-duration=60;room-id=100;target-user-id=789;tmi-sent-ts=1700000000000 :tmi.twitch.tv CLEARCHAT #chan :bob",
        );
        let (action, login_action) = prepare_message_for_storage(timeout, &ignored);
        assert!(matches!(
            action,
            IngestAction::Store {
                message_source: Some(_),
                redacted: false,
                ..
            }
        ));
        assert_eq!(
            login_action,
            ObservedLoginAction::ClearedStaleLogin {
                cleared_user_id: "123".to_owned(),
                stale_login: "bob".to_owned(),
            }
        );
    }
}
