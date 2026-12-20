/// <reference types="vite/client" />

let cfg = {
  client_id: "nld8y6rt7f5u7l1xuq4eni8pzp8mjo",
  redirect_uri: "https://recent-messages.robotty.de/authorized",
  // human readable strings for the home page and API documentation
  messages_expire_after: "24 hours",
  channels_expire_after: "24 hours",
  sessions_expire_after: "7 days",
  max_buffer_size: "800",
  github_link: "https://github.com/robotty/recent-messages2",
  // used for both the documentation as well as the actual API calls made by the web app. Don't include a trailing slash
  api_base_url: "https://recent-messages.robotty.de/api/v2",

  service_owner_info:
    "The recent-messages service is created and run by me, randers.",
  issues_url: "https://github.com/robotty/recent-messages2/issues",
  general_contact_email_rot13: "ehora.naqref@ebobggl.qr",
  // don't include a trailing slash
  repo_url: "https://github.com/robotty/recent-messages2",
  enable_donation_section: true,

  // Remember to update privacy_last_updated_on when updating these!
  privacy_controller_name: "Ruben Anders",
  privacy_how_do_i_store_your_data:
    "The collected data described above is securely stored on a server hosted " +
    "in Nuremberg (Nürnberg), Germany at my hosting provider Hetzner Online GmbH " +
    "(Hetzner Online GmbH, Industriestr. 25, 91710 Gunzenhausen, Germany, Tel. " +
    "+49 9831 505-0, E-Mail info@hetzner.com - " +
    "https://www.hetzner.com/legal/legal-notice/). Hetzner operates ISO/IEC 27001 " +
    "certified data centers with strict physical access controls and 24/7 video " +
    "surveillance to ensure data is kept safe " +
    "(https://www.hetzner.com/legal/privacy-policy/).",
  privacy_contact_email_rot13: "ehora.naqref@ebobggl.qr",
  privacy_last_updated_on: "20 December 2026",
};

export type Config = typeof cfg;

if (import.meta.env.DEV) {
  cfg = {
    ...cfg,
    client_id: "199iyze11rzmuu05ddxqzix4g8soou",
    redirect_uri: "http://localhost:5173/authorized",
    api_base_url: "http://localhost:5173/api/v2",
  };
}

export default cfg;
