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

## One file that sets it all up

[hosting/oracle-setup.sh](../hosting/oracle-setup.sh) goes into the box for a start script when a
server is created on Oracle's site, or runs as root on any fresh Ubuntu 24.04 machine. Before that, put
`yes` after `terms=` once you accept the terms of Let's Encrypt. It gets the branch `deployment` and
starts `nacre-update`, which does the first setup the same way as every later update.

- **Ports to open:** TCP 80, 443 and 7881, UDP 3478 and 7882. Calls from networks that only let web
  pages through come in on 443 too: nginx looks at the name that a visitor asks for and passes them on to LiveKit's TURN.
- **Name:** without a domain it takes one from [sslip.io](https://sslip.io), made of the public
  address. Everyone's address on the server ends with it, so it can't change later. For a real
  launch, set `NACRE_NAME` and `NACRE_TURN_NAME` to names of your own first.
- **Secrets:** made on the machine at the first run, in `/etc/nacre`. None is in this repository.
- **Accounts:** only with an invite code. `sudo nacre-invite` makes one for one person and one day,
  `sudo nacre-invite 10 48` one for ten people and two days.
- **Messages and files go after 30 days**, see [PRIVACY.md](PRIVACY.md). Synapse deletes them, and
  `nacre-forget` looks every night after what it leaves behind. `NACRE_KEEP_DAYS` in
  `/etc/nacre/answers` changes the time.
- **Backups:** a copy of the database every night in `/var/backups/nacre`, kept for two days. Older ones
  would keep old messages alive.
- **Tried:** the workflow [Server](../.github/workflows/server.yml) runs the file on a clean Arm
  machine that has only an inner address, as in a cloud, and then the whole test from the outside.

### Updates: push to `deployment`

A push to that branch is all it takes:

1. The workflow [Server](../.github/workflows/server.yml) sets up a whole server with that version on
   a clean machine, tries updates on it, and runs the whole test against it.
2. The real server looks every two minutes. It takes the version only if GitHub says that this very
   workflow passed for a push to `deployment` in this repository. Pull requests and copies of the
   repository don't count.
3. It copies the database, puts the new version in place, and checks chats, calls, tickets and the
   database from where the app comes in. Only what changed gets restarted.
4. If a check fails it goes back to the version before, with the copied database if need be, and never
   tries that version again.
5. The workflow [Live](../.github/workflows/live.yml) turns red if the version doesn't arrive.

So GitHub holds no key to the server, and no port is open for updates. Whoever may push to this
repository decides what runs on the server. `https://…/.well-known/nacre/version` says which version
that is, and `sudo nacre-update status` which ones were refused.

### Oracle's always-free services

As Oracle's own page has it in December 2026: 2 processors and 12 GB of memory on `VM.Standard.A1.Flex`,
200 GB of disks in all, five disk backups and 10 TB of traffic a month, in the home region only.
They stay free after the 30-day trial, as long as nothing goes past them.

| Used | Left out, and why |
|---|---|
| One Arm server with both processors and all 12 GB | The two small AMD servers: a second machine to look after, with too little memory to help |
| 150 GB of its disk, 50 GB kept free for a rescue machine | Oracle's own databases: Synapse needs PostgreSQL |
| 10 TB of traffic a month | Copies of the whole disk: they would keep messages alive that were deleted |
| One public address and network | Load balancer: there is one server. Object storage: the server would need a key to the account |

Oracle may stop a server when its processor, memory and network all stay under a fifth for a week.
PostgreSQL gets a quarter of the memory, as its manual suggests, which also keeps the server above that.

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

Back up PostgreSQL for as long as messages may live, and keep `/etc/nacre` safe. Someone who
takes all of it gets who, when and how much. They get no message, file, call or key that opens one.
Whoever controls the server can also refuse service, or add a device to someone's account, which the
app refuses to send to until that person approves it.

## Before the first users

- An outside review of the encryption. Until then it isn't for people who depend on it.
- A look at how many calls one LiveKit machine carries: it was only tried with eight people in one call.
- Monitoring for all four services, and a tested restore.
- Notifications for iPhones, and for Android phones that have the app closed. They need a push gateway and an Apple and a Google account, see [RELEASE.md](RELEASE.md).
