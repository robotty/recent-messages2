<script lang="ts">
  import config from "../../../config";
  import ObfuscatedEmail from "#lib/ObfuscatedEmail.svelte";

  // Remember to update privacy_last_updated_on in config.ts when making changes here!
</script>

<svelte:head>
  <title>Privacy Policy – recent-messages</title>
</svelte:head>

<h1>Privacy Policy</h1>

<p>
  This privacy policy explains how I collect, use, store, and share personal
  data when you use this website and the recent-messages service, and what
  rights you have under the General Data Protection Regulation (GDPR).
</p>

<h4>Controller</h4>
<p>
  The data controller responsible for processing personal data on this service
  is
  <strong>{config.privacy_controller_name}</strong>. You can reach me at:
  <ObfuscatedEmail rot13={config.privacy_contact_email_rot13} linked={false} />
</p>

<h4>
  What data do I collect? How do I collect it? How is it used and shared? How
  long is it stored?
</h4>
<p>I process the following categories of personal data:</p>
<ul>
  <li>
    <strong>Public Twitch.tv chat messages</strong>
    <br />
    Individual chat messages and related room/moderation events sent to Twitch.tv
    channels that this service is actively listening to. These are received indirectly
    from Twitch's public IRC messaging API (https://dev.twitch.tv/docs/irc).
    <br />
    The service only listens to a channel if someone has requested its recent messages
    within the last {config.channels_expire_after} and the channel has not been blacklisted.
    It automatically stops listening within 30 minutes once a channel has not been
    accessed for {config.channels_expire_after}.
    <br />
    Stored messages are organized into 1-hour database chunks and automatically permanently
    deleted once all messages in a chunk are older than
    {config.messages_expire_after}. Because deletion runs every 30 minutes, an
    individual message may remain stored for up to approximately 1.5 hours
    beyond
    {config.messages_expire_after}.
    <br />
    <em>Recipients:</em> Collected messages are served publicly through an
    unauthenticated HTTP API to any requesting Twitch chat client (such as
    Chatterino or DankChat) or other API caller.
    <br />
    <em>Moderated messages:</em> When a moderator deletes a message or
    bans/times out a user, the underlying message is flagged (<code>
      rm-deleted=1
    </code>) rather than immediately erased, and remains stored until it expires
    (or until the channel owner purges the channel's messages). Callers may omit
    flagged messages via the API.
    <br />
    <em>Opted-out users:</em> If you opt out on the
    <a href="/settings">Settings</a> page, future messages you send in any
    channel are never stored with personal data—only a timestamped, anonymized
    placeholder marker is kept. Replies to your messages have their quoted
    parent metadata replaced with an anonymized placeholder, and
    <code>CLEARMSG</code>
    and targeted <code>CLEARCHAT</code> events for your account are dropped. Messages
    sent before opting out are immediately redacted when exported by the API and physically
    deleted when their chunk expires.
  </li>
  <li>
    <strong>Opt-out and blocklist records</strong>
    <br />
    If you blacklist your own channel, the service stores your channel's login name
    and the timestamp of the setting until you turn it off.
    <br />
    If you opt out your personal account across all channels, the service stores your
    immutable Twitch user ID, your last known lowercase Twitch login name, and the
    timestamp of the setting until you turn it off. The login name is stored only
    because certain Twitch IRC events (such as <code>CLEARMSG</code>, which
    contains the deleted message text, and some reply-thread tags) do not
    include a user ID; it is automatically cleared if another account takes over
    that username, and refreshed if your account renames.
  </li>
  <li>
    <strong>Basic Twitch.tv profile and session data (Login only)</strong>
    <br />
    If and when you sign in using Twitch Login, the service retrieves your Twitch
    username, display name, Twitch user ID, and profile picture URL from the Twitch
    API (https://dev.twitch.tv/docs/api/), along with Twitch OAuth access and refresh
    tokens used to verify that your authorization remains active. The actual profile
    picture image is never downloaded or stored.
    <br />
    This data is used solely to authenticate you on the
    <a href="/settings">Settings</a> page so you can manage channel
    blacklisting, channel message purging, and personal message opt-out, and to
    display your username and profile picture in the navigation bar.
    <br />
    Session data is stored on my server, and your basic profile data plus a session
    token (excluding Twitch OAuth tokens) are stored in your browser's
    <code>localStorage</code> so you stay signed in across visits. On the server
    side, a session automatically becomes expired and inaccessible after
    {config.sessions_expire_after} without activity. In your browser, the stored data
    is permanently deleted if you visit the site after
    {config.sessions_expire_after} of inactivity. Clicking "Log out" permanently deletes
    the session from both the server and your browser's
    <code>localStorage</code>.
  </li>
  <li>
    <strong>Server and diagnostic logs</strong>
    <br />
    In the standard production configuration, HTTP access logs are disabled. Application
    diagnostic and error logs may temporarily record technical metadata (such as request
    paths or usernames during OAuth token refresh) for troubleshooting and service
    stability.
  </li>
</ul>

<h4>Legal bases for processing</h4>
<ul>
  <li>
    <strong>Public Twitch.tv chat messages:</strong> Processed under
    <strong>Article 6(1)(f) GDPR (legitimate interest)</strong>. The legitimate
    interest is providing short-lived scrollback and chat context for public
    Twitch channels to chat clients and their users. This interest is balanced
    against data subjects' rights through very short retention (roughly
    {config.messages_expire_after}), the public nature of Twitch chat, the lack
    of profiling or long-term archiving, and self-service opt-out controls for
    both channel owners and individual chatters. Because messages are collected
    indirectly from Twitch rather than directly from each chatter, notifying
    every individual sender directly would involve disproportionate effort;
    accordingly, this public privacy policy provides notice in accordance with
    <strong>Article 14(5)(b) GDPR</strong>.
  </li>
  <li>
    <strong>Opt-out and blocklist records:</strong> Processed under
    <strong>Article 6(1)(c) GDPR</strong> (complying with objections and erasure
    requests under Articles 17 and 21 GDPR) and
    <strong>Article 6(1)(f) GDPR</strong> (ensuring opted-out channels and users are
    not re-recorded).
  </li>
  <li>
    <strong>Login profile and session data:</strong> Processed under
    <strong>Article 6(1)(b) GDPR</strong> (providing the authenticated settings
    and opt-out features you request) and
    <strong>Article 6(1)(c) / Article 6(1)(f) GDPR</strong> (verifying your
    identity before applying opt-out or purge actions). Browser
    <code>localStorage</code> is used solely because it is strictly necessary to
    keep you signed in as requested (<strong>§ 25(2) Nr. 2 TDDDG</strong>).
  </li>
</ul>

<h4>How do I store your data?</h4>
<p>{config.privacy_how_do_i_store_your_data}</p>
<p>
  My hosting provider processes this data on my behalf as a data processor
  pursuant to Article 28 GDPR.
</p>

<h4>What are your data protection rights?</h4>
<p>
  Under the GDPR, you have the following rights regarding your personal data:
</p>
<ul>
  <li>
    <em>The right of access (Art. 15 GDPR)</em> – You have the right to obtain confirmation
    as to whether I process your personal data and to receive a copy of it.
  </li>
  <li>
    <em>The right to rectification (Art. 16 GDPR)</em> – You have the right to request
    correction of inaccurate personal data or completion of incomplete data.
  </li>
  <li>
    <em>The right to erasure (Art. 17 GDPR)</em> – You have the right to request the
    erasure of your personal data under certain conditions.
  </li>
  <li>
    <em>The right to restriction of processing (Art. 18 GDPR)</em> – You have the
    right to request restriction of processing under certain conditions.
  </li>
  <li>
    <em>The right to object to processing (Art. 21 GDPR)</em> – Where processing is
    based on legitimate interests (Art. 6(1)(f) GDPR), you have the right to object
    on grounds relating to your particular situation. I will then stop processing
    your data unless I demonstrate compelling legitimate grounds that override your
    interests, rights, and freedoms.
  </li>
  <li>
    <em>The right to data portability (Art. 20 GDPR)</em> – You have the right to
    receive the personal data you provided in a structured, commonly used, and machine-readable
    format, or to request transfer to another controller where applicable.
  </li>
  <li>
    <em>The right to lodge a complaint (Art. 77 GDPR)</em> – You have the right to
    lodge a complaint with a data protection supervisory authority, in particular
    in the EU Member State of your habitual residence, place of work, or place of
    the alleged infringement.
  </li>
</ul>

<p>
  Exercising your data protection rights—including receiving your first copy of
  personal data—is free of charge. Only where a request is manifestly unfounded,
  excessive (in particular because of its repetitive character), or requests
  additional copies may I charge a reasonable fee based on administrative costs
  or refuse to act on the request (Article 12(5) and Article 15(3) GDPR).
</p>
<p>
  If you make a request, I have one month to respond to you. To exercise any of
  these rights, please email me at:
  <ObfuscatedEmail rot13={config.privacy_contact_email_rot13} linked={false} />
</p>
<p>
  You can also use the automated controls on the
  <a href="/settings">Settings</a> page at any time to:
</p>
<ul>
  <li>
    blacklist your own Twitch.tv channel so no messages from it are collected or
    served, and/or purge messages currently stored for your channel; and
  </li>
  <li>
    opt out your personal Twitch.tv account so your messages are not recorded or
    returned in <em>any</em> channel.
  </li>
</ul>

<h4>Privacy policies of other websites</h4>
<p>
  This website contains links to other websites. This privacy policy applies
  only to this website and service, so if you click on a link to another
  website, you should read their privacy policy.
</p>

<h4>Changes to this privacy policy</h4>
<p>
  I keep this privacy policy under regular review and post any updates on this
  page. This privacy policy was last updated on
  {config.privacy_last_updated_on}.
</p>

<h4>How to contact me</h4>
<p>
  If you have any questions about this privacy policy, the data I hold about
  you, or if you would like to exercise one of your data protection rights,
  please email me at:
  <ObfuscatedEmail rot13={config.privacy_contact_email_rot13} linked={false} />
</p>
