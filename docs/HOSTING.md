# Running the servers

What the app needs when it goes live. The tests run exactly these parts on one computer
([tests/servers.sh](../tests/servers.sh)); nothing here has run in production yet.

| Part | What it does | What it can see |
|---|---|---|
| Synapse 1.167.1, unmodified | Accounts, chats, encrypted files | Who talks to whom and when, never what |
| PostgreSQL | Synapse's database. SQLite is for tests only | The same |
| LiveKit 1.14.1, unmodified | Passes call media on | Who is in a call, sizes and timing, no picture or sound |
| `nacre-call-token` (this repository) | Hands out call tickets to signed-in people | User name, device and a random call name |
| A web server with TLS, such as nginx or Caddy | The only part that faces the internet for chats | Addresses and timing |

## Addresses

For a server name `example.org`:

- `https://matrix.example.org/_matrix/` goes to Synapse, port 8008.
- `https://matrix.example.org/_nacre/call/ticket` goes to `nacre-call-token`, port 8090.
- `wss://calls.example.org/` goes to LiveKit, port 7880. Media goes straight to LiveKit, so open
  its UDP port and its TCP port 7881 in the firewall as well.
- `https://example.org/.well-known/matrix/client` holds `{"m.homeserver": {"base_url": "https://matrix.example.org"}}`,
  with the header `Access-Control-Allow-Origin: *`.

Offer TLS 1.3 with the group `X25519MLKEM768` first. Content is safe without it, but it also keeps
names, times and passwords on the way to the server from being read later.

## Synapse

Start from [tests/synapse-extra.yaml](../tests/synapse-extra.yaml) and change this:

- Remove every `rc_...` line. Those switch the limits off for the tests.
- Replace `enable_registration_without_verification` with e-mail, tokens or a single sign-on.
- Keep `max_event_delay_duration`. Without it a phone that loses its connection stays in the call.
- Keep `federation_domain_whitelist: []` for a closed server. Other Matrix servers only help when
  their users have this app, since it speaks to no other.
- Set `redaction_retention_period: 1d`. The default keeps the unreadable remains of deleted messages
  for seven days.
- The ticket service asks Synapse who a proof belongs to, so one inside listener needs the resource
  `openid` (it's part of `federation`).
- `url_preview_enabled` stays off: a preview would tell the server which links people send.

## The ticket service

All settings come from the environment: `MATRIX_SERVER_NAME`, `MATRIX_URL` (Synapse, from the inside),
`LIVEKIT_URL` (`wss://calls.example.org`), `LIVEKIT_KEY`, `LIVEKIT_SECRET` and `LISTEN`. Make the
secret with `openssl rand -hex 32` and use the same pair in LiveKit's `keys`. It keeps no data.
In LiveKit, leave recording (egress) out. It would only record noise.

## Backups and what a break-in means

Back up PostgreSQL and Synapse's `media_store`, and keep `homeserver.signing.key` safe. Someone who
takes all of it gets who, when and how much. They get no message, file, call or key that opens one.
Whoever controls the server can also refuse service, or add a device to someone's account, which the
app refuses to send to until that person approves it.

## Before the first users

- An outside review of the encryption. Until then it isn't for people who depend on it.
- A look at how many calls one LiveKit machine carries: it was only tried with eight people in one call.
- Monitoring for all four services, and a tested restore.
- Notifications for iPhones, and for Android phones that have the app closed. They need a push gateway and an Apple and a Google account, see [RELEASE.md](RELEASE.md).
