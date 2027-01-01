# Host Nacre Chat yourself: Synapse, LiveKit and the rest

You need one Ubuntu 24.04 machine with a public address and two names that point to it. One script sets up chats, calls,
certificates and updates. The short way, step by step, with costs and with when to choose something else:
[self-host encrypted chat and calls on one Ubuntu server](https://orion2809.github.io/PQC/self-host-encrypted-chat/).
This page has the details. These are the parts, and the tests run them on one computer
([tests/servers.sh](../tests/servers.sh)):

| Part | What it does | What it can see |
|---|---|---|
| Synapse 1.167.1, unmodified | Accounts, chats, encrypted files | Who talks to whom and when, and all names and pictures. No message, file or call |
| PostgreSQL | Synapse's database. SQLite is for tests only | The same |
| LiveKit 1.14.1, unmodified | Passes call media on | Who is in a call, sizes and timing, no picture or sound |
| `nacre-call-token` (this repository) | Hands out call tickets to signed-in people | User name, device and a random call name |
| A web server with TLS, such as nginx or Caddy | The only part that faces the internet for chats | Addresses and timing |

## The workflow Oracle makes the server

[.github/workflows/oracle.yml](../.github/workflows/oracle.yml) runs
[hosting/oracle-machine.py](../hosting/oracle-machine.py) with an API key for your Oracle account. In a
compartment `nacre` of its own it makes a network with the ports below open, a reserved public address,
and one Arm machine (`VM.Standard.A1.Flex`, 2 processors, 12 GB, a 150 GB disk) with
[hosting/oracle-setup.sh](../hosting/oracle-setup.sh) as its start script. All of it is within what
Oracle gives away for good, see below. Before it makes anything it adds
up what the rest of the account uses: another Arm machine, disks past 200 GB or a region other than the
home region stop it, since that is where a bill would start. Every run leaves the account the same way,
so running it again is safe; it only starts the machine again when Oracle stopped it. When Oracle has
no room for an Arm machine, which happens, the address is kept and the next run asks again. Some regions
have no room for weeks on end. For those there is the variable `NACRE_SMALL_MACHINE`: set to `yes`, a run
whose wait for an Arm machine is over asks for one of Oracle's two small AMD machines instead
(`VM.Standard.E2.1.Micro`: an eighth of a processor, 1 GB of memory, a 50 GB disk), which is free as
well and enough for a test with a few people, though slow. To move to the Arm machine later, take the
variable away, terminate the small machine *with* its disk on Oracle's site, and run the workflow: an
Arm machine can't start from an AMD disk, so the new server starts from scratch, with new accounts, and the chats
that people have on their devices stay closed. To keep both, go by [Moving to another machine](#moving-to-another-machine):
the address is reserved and stays the same, and with it the name.

You need a repository of your own for this: fork this one, and turn on its Actions and the workflow *Oracle*, which GitHub
leaves off in a fork. The server still gets its updates from this repository, unless you change that, see
[the readme](../README.md#good-to-know).

What goes into your repository's settings, under *Secrets and variables → Actions*, before the first run:

| Secret | From |
|---|---|
| `OCI_CLI_USER`, `OCI_CLI_TENANCY`, `OCI_CLI_FINGERPRINT`, `OCI_CLI_REGION` | On Oracle's site: your profile → *API keys* → *Add API key* → *Generate API key pair*. The box *Configuration file preview* shows `user`, `tenancy`, `fingerprint` and `region` |
| `OCI_CLI_KEY_CONTENT` | The private key from the same dialog, the whole `.pem` file |

| Variable | |
|---|---|
| `NACRE_LETSENCRYPT_TERMS` | `yes`, once you accept [the terms of Let's Encrypt](https://letsencrypt.org/repository/). Without it no machine is made |
| `NACRE_SSH_KEY` | Your public SSH key, to log in as `ubuntu`. Without it nobody can type `sudo nacre-invite`, so nobody gets an account. The machine takes it only when it's made: it can't be added later. A new one doesn't lock the old one out: change `/home/ubuntu/.ssh/authorized_keys` on the machine for that |
| `NACRE_NAME`, `NACRE_TURN_NAME` | Names of your own. Set them before the first run too, its log shows the address, and then let both names lead there: the machine tries again every ten minutes until that works. Without them it takes names from sslip.io, which can never change |
| `NACRE_DISK_GB`, `NACRE_DISK_VPUS` | 150 and 10 unless set. `NACRE_DISK_VPUS=0` is the slower disk tier, see below |
| `NACRE_SMALL_MACHINE` | `yes`: when a run's wait for an Arm machine is over, it makes one of the small AMD machines instead, see above |

Then *Actions → Oracle → Run workflow*: with *plan* ticked it only says what it would do with your
account; without, it does it. From then on it runs every half hour by itself. GitHub may switch that off when nothing
was committed to your repository for 60 days, and tells you by mail: switch it on again under *Actions* then. The address goes into
`hosting/address`, which the workflow [Live](../.github/workflows/live.yml) reads; push `main` to
`deployment` as usual to carry it there. The machine itself takes the branch `deployment` only once
the workflow Server passed for it, like every later update.

An API key of your own user does it. A user of its own is safer, since the key then can't touch the
rest of the account: put it in a group `nacre-deploy` with this policy. The first two lines are for
the inventory and the Ubuntu image, the third for the compartment. Not tried yet.

    Allow group nacre-deploy to inspect all-resources in tenancy
    Allow group nacre-deploy to read instance-images in tenancy
    Allow group nacre-deploy to manage compartments in tenancy
    Allow group nacre-deploy to manage all-resources in compartment nacre

Whoever may push to this repository can change the workflow and so use the key. That is the same
circle of people who decide what runs on the server.

### By hand instead

[hosting/oracle-setup.sh](../hosting/oracle-setup.sh) also goes into the box for a start script when a
server is created on Oracle's site, or runs as root on any fresh Ubuntu 24.04 machine with a public IPv4 address. Before that, put
`yes` after `terms=` once you accept the terms of Let's Encrypt. It gets the branch `deployment` and
starts `nacre-update`, which does the first setup the same way as every later update.

- **Ports to open:** TCP 80, 443 and 7881, UDP 3478 and 7882. Calls from networks that only let web
  pages through come in on 443 too: nginx looks at the name that a visitor asks for and passes them on to LiveKit's TURN.
- **Name:** without a domain it takes one from [sslip.io](https://sslip.io), made of the public
  address. Everyone's address on the server ends with it, so it can't change later. For a real
  launch, set `NACRE_NAME` and `NACRE_TURN_NAME` to names of your own first. Whoever runs sslip.io could get
  a certificate for such a name and stand between the app and the server.
- **Certificates:** anybody who controls the line to the server could get one for its name as well. With a name of your
  own, add two CAA records to each of the two names: `0 issue "letsencrypt.org; validationmethods=http-01; accounturi=…"`,
  where `sudo certbot show_account` says the address of the account, and `0 issuewild ";"`. Sign the domain with DNSSEC, if whoever sells it to you offers that.
- **Secrets:** made on the machine at the first run, in `/etc/nacre`. None is in this repository.
- **Accounts:** only with an invite code. `sudo nacre-invite` makes one for one person and one day,
  `sudo nacre-invite 10 48` one for ten people and two days. `sudo nacre-invite none` ends all that are open.
- **People:** `sudo nacre-person` shows who has an account. `sudo nacre-person password NAME` gives someone who forgot
  theirs a new one; it doesn't open older messages, for that they need their recovery key or another device.
  `sudo nacre-person remove NAME` closes the account of someone who has left: they're taken out of all chats, and
  their devices clear themselves once the app is opened there with a connection. Whoever wants to keep the chats can.
  If they're the only admin of a group, let them make somebody else an admin in the app first: nobody can add people to it or
  change it afterwards.
- **Messages and files go after 30 days**, see [PRIVACY.md](PRIVACY.md). Synapse deletes them, and
  `nacre-forget` looks every night after what it leaves behind. `NACRE_KEEP_DAYS` in
  `/etc/nacre/answers` changes the time, from 1 to 3650 days. With a smaller number everything older is deleted within
  some hours, also what somebody hasn't fetched yet.
- **Answers:** what `/etc/nacre/answers` says counts two minutes after it was changed. Only the two
  names count once, at the first setup. If it doesn't work,
  `journalctl -u nacre-update` says why; `sudo nacre-update again` tries once more.
- **The disk:** each person can send files up to a fiftieth of the disk in a day (at least 1 GB), and a tenth of it
  (at least 3 GB) in the time that files stay. Everything else that someone keeps on
  the server, like messages and settings, may take a fiftieth of it, or 1 GB if that's more; whoever is
  over it can only read and take things away until there's less (`NACRE_STORED_MB`). `nacre-guard` looks every minute: with the disk 90% full nobody can send files any more, at
  96% nobody can write, and it goes on by itself once there's room. `NACRE_NO_FILES_AT` and
  `NACRE_NO_WRITING_AT` in `/etc/nacre/answers` change the two. `journalctl -u nacre-guard` says when
  that was. To make room, enlarge the disk at your provider, and then run
  `sudo nacre-update again`, since each person's share goes by its size. Or keep messages and files for fewer days. This shows who takes the most room:
  `sudo -u synapse psql synapse -c 'select user_id, pg_size_pretty(sum(media_length)) from local_media_repository group by 1 order by sum(media_length) desc limit 5'`
- **Backups:** a copy of the database every night in `/var/backups/nacre`, kept for two days. Older ones
  would keep old messages alive. **They lie on the same disk as the server.** If that disk dies, all accounts are gone, and
  nobody can open the chats that are still on their devices. So every day or two bring to another computer: the newest file from
  `/var/backups/nacre`, the folder `/etc/nacre`, `/var/lib/nacre/removed` and `/var/lib/nacre/closed` if they're there, and
  `/var/lib/synapse` if the photos and files matter, which aren't in the copy. Only root can read them. Keep them as safe as the
  server, and delete them there after two days, too: messages stay in them, locked, and who wrote to whom. With them a new machine takes over, see
  [Moving to another machine](#moving-to-another-machine).
  On the other computer, with your server's name (it says so if one of the last two isn't there, which is fine):
  `ssh ubuntu@chat.example.com 'sudo tar c -C / var/backups/nacre etc/nacre var/lib/nacre/removed var/lib/nacre/closed' > nacre.tar`
  If no new one can be made, the newest stays for two weeks, and
  `sudo nacre-check` says so. `sudo nacre-restore` goes back to the newest one, see
  [Going back to a copy](#going-back-to-a-copy) before you do it in any other way.
- **Tried:** the workflow [Server](../.github/workflows/server.yml) runs the file on a clean Arm
  machine that has only an inner address, as in a cloud, and then the whole test from the outside.
  [tests/oracle_machine.py](../tests/oracle_machine.py) runs `oracle-machine.py` against a stand-in
  for Oracle's cloud: a fresh account gets exactly the free things, a second run changes nothing,
  anything that would cost money stops it.

### Updates: push to `deployment`

A push to that branch is all it takes:

1. The workflow [Server](../.github/workflows/server.yml) sets up a whole server with that version on
   a clean machine, tries updates on it, and runs the whole test against it.
2. The real server looks every two minutes. It takes the version only if GitHub says that this very
   workflow passed for a push to `deployment` in this repository. Pull requests and copies of the
   repository don't count, nor does another repository under the same name. A version older than the
   one that runs isn't taken either: that needs `sudo nacre-update allow` on the machine.
3. It fetches and builds everything first, while the server goes on as it is. If that doesn't work,
   because the network, the disk or another installation is in the way, it tries again ten minutes later.
4. It copies the database, puts the new version in place, and checks chats, calls, tickets and the
   database from where the app comes in. Only what changed gets restarted.
5. If a check fails it goes back to the version before, with the copied database if need be. The
   version gets a second try an hour later, then it's refused. If the version before doesn't come up
   either, it's the machine's trouble: it tries that one again every two minutes, and refuses nothing.
6. The workflow [Live](../.github/workflows/live.yml) turns red if the version doesn't arrive.

So GitHub holds no key to the server, and no port is open for updates. Whoever may push to this
repository decides what runs on the server. `https://…/.well-known/nacre/version` says which version
that is, and `sudo nacre-update status` which ones were refused or wait for another try. If something on the
machine has kept the lock for more than three hours, so that nothing gets in, it says that as well.
`sudo nacre-update allow` takes what the branch holds now, also if it was refused before. For a version from before January 2027, run `sudo chown nacre-build: /var/lib/nacre-build` first, or it can’t be built.
`status` also says when Ubuntu has put in a new kernel, which only counts after `sudo reboot`. That ends calls, so
the server doesn't do it by itself.

### Oracle's always-free services

As [Oracle's own page](https://docs.oracle.com/en-us/iaas/Content/FreeTier/resourceref.htm) has it in
December 2026: 1,500 processor-hours and 9,000 GB-hours a month on `VM.Standard.A1.Flex`, which is
2 processors and 12 GB of memory for a whole month; 200 GB of disks in all and 10 TB of traffic a
month, in the home region only. They stay free after the 30-day trial, as long as
nothing goes past them. An account that was never upgraded to *Pay As You Go* can't be billed at all;
one that was is billed for whatever goes past these amounts. `oracle-machine.py` keeps to them in
either case, and adds up the whole account first.

| Used | Left out, and why |
|---|---|
| One Arm server with both processors and all 12 GB; or, with `NACRE_SMALL_MACHINE`, one of the two small AMD servers while Oracle has no room for an Arm one | The other small AMD server: a second machine to look after, with too little memory to help |
| 150 GB of its disk, 50 GB kept free for a rescue machine | Oracle's own databases: Synapse needs PostgreSQL |
| 10 TB of traffic a month | Copies of the whole disk: they would keep messages alive that were deleted. If the machine goes but its disk stays, the next run starts a new machine from that disk |
| One reserved public address, which stays when the machine goes. Oracle asks nothing for addresses | Load balancer: there is one server. Object storage: the server would need a key to the account |
| One network and one compartment | Oracle's agent for running commands on the machine: with it, the key in GitHub would be a key to the server |

- The disk runs at Oracle's default speed, *Balanced* (10 units per GB). Oracle's page on what is free
  says nothing about speed, and that is what Oracle's own site makes for a free machine. On an account
  upgraded to *Pay As You Go*, set `NACRE_DISK_VPUS` to `0` before the first run if you want to be
  certain: the slower tier has no speed units that could be billed.
- Oracle may stop a server when its processor, memory and network all stay under a fifth for a week.
  PostgreSQL gets a quarter of the memory, as its manual suggests, which also keeps the server above
  that (an eighth on a small machine, which gets a 4 GB swap file as well). Should Oracle stop it
  anyway, the workflow Oracle starts it again within half an hour.

*The rest of this part is for whoever sets up the single parts by hand. The file above has done all of it.*

## Addresses

For a server name `example.org`:

- `https://matrix.example.org/_matrix/` goes to Synapse, port 8008.
- `https://matrix.example.org/_nacre/call/ticket` goes to `nacre-call-token`, port 8090.
- `https://matrix.example.org/_nacre/device` goes to Synapse too. An app whose sign-in is over asks there whether its
  device was removed, and only then deletes its chats.
- `wss://calls.example.org/` goes to LiveKit, port 7880. Media goes straight to LiveKit, so open
  its UDP port and its TCP port 7881 in the firewall as well.
- `https://example.org/.well-known/matrix/client` holds `{"m.homeserver": {"base_url": "https://matrix.example.org"}}`,
  with the header `Access-Control-Allow-Origin: *`.

Offer TLS 1.3 with the group `X25519MLKEM768` first. Content is safe without it, but it also keeps
names, times and passwords on the way to the server from being read later. Only the connection to LiveKit
is made by the system's web view, which doesn't know that group before iOS and macOS 26, and on Linux depends on the
system. So who was in which call could be read there later.

## Synapse

Take the settings that [settings.py](../hosting/server/settings.py) writes for a server of its own, and the ways in
from the [Caddyfile](../hosting/server/Caddyfile) and [nginx.conf](../hosting/server/nginx.conf). Don't start from the
settings for the tests: they switch the limits off. What matters most:

- The proxy in front has to set `X-Forwarded-For` itself, and never pass on what a visitor sends. Synapse and the
  ticket service count tries by it.
- `retention`, `media_retention` and `forgotten_room_retention_period`: without them messages and files stay for good.
- A log level of WARNING. Synapse's own one writes down who asked for what.
- `password_config` with at least 10 characters, `user_ips_max_age`, and `presence` off.
- Only the paths that the Caddyfile lets through. Nothing under `/_matrix/federation` or `/_synapse` has to be reached
  from outside.
- Keep the module `nacre_events.Events`, and start Synapse with `PYTHONPATH` set to the folder that
  [nacre_events.py](../hosting/server/nacre_events.py) is in. Without it one member can make a chat too
  large for all the others.
- Replace `enable_registration_without_verification` with e-mail, tokens or a single sign-on.
- Keep `max_event_delay_duration`, and at a minute. Without it a phone that loses its connection stays in the call, and
  with more a device that was removed can go on for that long.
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

Keep copies of PostgreSQL somewhere else, see **Backups** above, no older ones than messages may live, and keep `/etc/nacre` safe. Someone who
takes all of it gets who, when and how much. They get no message, file, call or key that opens one.
Whoever controls the server can also refuse service, have every app delete its chats by signing it out, or add a
device to someone's account, which the app refuses to send to until that person approves it.

### Going back to a copy

    sudo nacre-restore                                        # to the newest copy
    sudo nacre-restore /var/backups/nacre/synapse-2027-01-31.dump

**Never start Synapse with an older database in any other way.** The copy knows none of the sign-ins made
since, and they change every half hour. To an app that looks as if its device had been removed, and a
removed device deletes everything it holds, also messages that exist nowhere else. So the server has to
say first that it was put back. `nacre-restore` does that, and `nacre-update` when an update takes the
database back with it. By hand it's this line, after Synapse has stopped and *before* it starts again:

    date +%s%3N | sudo tee /var/www/nacre/about/restored

It's the time in milliseconds since 1970, at `https://…/.well-known/nacre/restored`. An app that heard
from the server before that time closes the chats and asks for the password, and then goes on with all it
has. Leave the file there: a device can come back after weeks. On a new machine that is to get an old
copy, make the folder and write the line before the first setup, since that starts Synapse with an empty database.

What people sent after the copy was made stays on the devices that got it. New accounts and new chats
since then are gone, and those people have to start again. A password that was changed since then is the
old one again. A device that was removed since then is back, but its sign-in isn't: remove it again. An account that `nacre-person` closed since then
is closed again at once, and invite codes from before don't count any more. Who had closed theirs in the app can't sign
in to it either, and `nacre-restore` names them, so that you can remove them. Whoever started
over since then has to do it once more, or their contacts go on with the identity from before. Whoever made a new
recovery key since then is asked by the app to make another one: the one that they wrote down opens nothing now.

### Moving to another machine

The name stays, since everyone's address ends with it. So this only works with a name of your own; one from
sslip.io belongs to the old address. If the old machine is gone, leave out the first step and take the copies that you have elsewhere.

1. On the old one, end the service for good, and leave the machine on: `sudo systemctl disable --now nacre-update.timer caddy synapse`.
   **Nothing of it may start again after the next steps, and the steps go in this order.** Whoever still reached the old server
   after the line with `restored` was written would lose all their chats once the new one answers. Then
   `sudo systemctl start nacre-backup` makes a last copy of the database, the newest file in `/var/backups/nacre`. The one
   from the night before lacks everything since.
2. On the new machine, before the first setup: put `/etc/nacre` of the old one in place, with
   `NACRE_IP=` and the new public address in `/etc/nacre/answers`, and `/var/lib/nacre/removed` and `/var/lib/nacre/closed`, which
   say what accounts were closed. Write the line with `restored`, see
   [above](#going-back-to-a-copy); `sudo mkdir -p /var/www/nacre/about` makes its folder.
3. If there are CAA records with `accounturi` (see **Certificates** above), take that part out of them: the new machine has another account at
   Let's Encrypt. Once it has its certificate, put the new address in.
4. Let both names (`/etc/nacre/name` and `/etc/nacre/turn-name`) lead to the new address, and do the first setup: get `oracle-setup.sh` as in
   [the readme](../README.md#2-one-file-sets-it-up), fill in only `terms=yes`, and run it. The names come from `/etc/nacre`.
5. Bring the copy of the database over, and the files that people sent, which lie in `/var/lib/synapse`. On the new machine they have to
   belong to Synapse: `sudo chown -R synapse: /var/lib/synapse`. Then run `sudo nacre-restore` with the copy.

When only the address of a machine changed, `NACRE_IP` is enough. `nacre-check` says when calls look for the server at
another address than the one it has.

### Ending a server

People keep the chats that are on their devices, and can read them there as long as they stay signed in.
Don't run `nacre-person remove` for everybody: that deletes the chats on their devices.

1. If the workflow Oracle made the machine, switch that workflow off first (on GitHub under **Actions**, **Oracle**, **Disable
   workflow**), and take its `OCI_…` secrets out of the repository. Otherwise it starts the machine again, or makes a new, empty one
   under the same name, and then the apps ask for a password that no longer exists.
2. Switch the machine off.
3. Before you give the address back, take both names out of your DNS. Whoever gets the address next would answer in the name of
   your server, and can sign everybody out and have the chats on their devices deleted.
4. Delete the machine with its disk, the copies that lie elsewhere, and the address last. With a name from sslip.io the address is
   the name: keep it as long as anybody has chats in the app.
5. Keep the domain for that long, too. Whoever buys it can do the same as in step 3.

### After a break-in

**If someone was on the machine,** don't clean it, set up a new one:

1. On the old one, if you still trust its newest copy of the database, bring that copy somewhere safe, with
   `/var/lib/nacre/removed` and `/var/lib/nacre/closed`, and `/var/lib/synapse` if people should keep the pictures and files of the last month.
   Of `/etc/nacre` take only `name` and `turn-name`, and look into them: one name each, and nothing else. In `removed` and `closed`
   each line has a time and one address, like `1798761600 @somebody:example.org`. Write `answers` anew by hand, with the lines
   `NACRE_…=` that you know, among them `NACRE_IP=` with the address of the new machine. The setup runs that file as root, so don't copy it.
   Never take a file that ends with `-secret`, and nothing from `tls`.
   Make the old certificate worthless with `sudo certbot revoke --cert-name nacre --reason keycompromise --no-delete-after-revoke`.
   Then switch the machine off. On Oracle, delete its
   disk as well: a new machine would start from it otherwise, with whatever was left there.
2. On the new one, before the first setup, put these files in place and write the line with `restored`, as under
   [Moving to another machine](#moving-to-another-machine), and let both names lead there. **Without that line every app that connects takes
   its account for closed and deletes its chats.** The first setup writes it by itself if it makes an empty database.
3. Do the first setup, and run `sudo nacre-restore` with the copy. Without a copy everybody
   needs a new account.
4. Make the stolen sign-ins and passwords worthless with the lines below, but without the two with `certbot`, and ask everybody to choose a new password.

**If only a copy of the database or of `/etc/nacre` got away,** this makes most of it worthless. Synapse keeps sign-ins in the database in
clear, so whoever has the copy can act as anyone in it until they're gone.

    sudo systemctl stop nacre-update.timer caddy synapse livekit nacre-ticket
    sudo -u synapse psql synapse -c 'delete from access_tokens' -c 'delete from refresh_tokens' -c 'delete from open_id_tokens' -c 'delete from registration_tokens'
    date +%s%3N | sudo tee /var/www/nacre/about/restored
    sudo sh -c 'rm -f /etc/nacre/*-secret /var/backups/nacre/* /var/lib/nacre/before-update.dump*'
    sudo bash -c 'set -a; . /etc/nacre/answers; NACRE_VERSION=$(cat /var/lib/nacre/version) /var/lib/nacre/releases/$(cat /var/lib/nacre/version)/hosting/server/install.sh'
    sudo certbot revoke --cert-name nacre --reason keycompromise --no-delete-after-revoke
    sudo certbot renew --force-renewal
    sudo systemctl start nacre-update.timer

The line with `install.sh` makes new secrets and starts everything. The old certificate lies in `/etc/nacre/tls`, and apps don't
ask whether one was revoked. Until it runs out, after 90 days at most, whoever has it and controls a network can stand in for
the server there and read a password that's typed. So ask people to sign in again at home or with mobile data, and not in
a network that they don't know. Then everyone has to sign in again. Because
of the line with `restored`, see [above](#going-back-to-a-copy), the apps ask for the password and keep what they
hold. Ask people to choose a new password as well. The stolen copy holds their old one only as a hash, but a
short one can be found from it.

## Before the first users

- An outside review of the encryption. Until then it isn't for people who depend on it.
- A look at how many calls one LiveKit machine carries: it was only tried with eight people in one call.
- Monitoring for all four services, and `nacre-restore` tried on the real machine.
- Notifications for iPhones, and for Android phones that have the app closed. They need a push gateway and an Apple and a Google account, see [RELEASE.md](RELEASE.md).
