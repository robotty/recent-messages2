CREATE TABLE ignored_user
(
    user_id    TEXT PRIMARY KEY         NOT NULL,
    -- Stored lowercase alongside immutable user_id because some Twitch IRC messages
    -- (notably CLEARMSG, which carries the full deleted message text, and sometimes
    -- reply-thread-parent-* tags) only include the user's login and no user-id.
    -- Nullable so a stale login can be cleared if another user takes over the username.
    user_login TEXT,
    ignored_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX ignored_user_user_login_idx
    ON ignored_user (user_login)
    WHERE user_login IS NOT NULL;

-- a NULL message_source indicates the message was ignored because the sender opted out of the service
ALTER TABLE message
    ALTER COLUMN message_source DROP NOT NULL;
