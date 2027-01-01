"""Writes the settings of all parts. install.sh runs it as root."""

import grp
import ipaddress
import os
import shutil
import sys
from pathlib import Path

import yaml

name, turn, ip, memory = sys.argv[1:]
keep = os.environ.get("NACRE_KEEP_DAYS") or "30"
# Before anything is written: with something else Synapse wouldn't start any more.
if not (keep.isascii() and keep.isdigit() and 1 <= int(keep) <= 3650):
    sys.exit(f"NACRE_KEEP_DAYS in /etc/nacre/answers has to be a number of days, and not {keep}")
keep = f"{int(keep)}d"
disk = shutil.disk_usage("/var/lib").total
here = Path(__file__).parent
kept = Path("/etc/nacre")
secret = {one: (kept / one).read_text().strip() for one in ("macaroon-secret", "form-secret", "livekit-secret")}


def write(path, text, group=None):
    """Only root and the one service that needs it can read what goes to a group."""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    part = path.with_name(path.name + ".part")
    with open(os.open(part, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o640 if group else 0o644), "w") as file:
        file.write(text)
    os.chmod(part, 0o640 if group else 0o644)
    os.chown(part, 0, grp.getgrnam(group).gr_gid if group else 0)
    part.replace(path)


synapse = Path("/etc/nacre/synapse")
write(synapse / "signing.key", (kept / "signing-key").read_text(), "synapse")
write(
    synapse / "log.yaml",
    yaml.safe_dump(
        {
            "version": 1,
            "disable_existing_loggers": False,
            "handlers": {"console": {"class": "logging.StreamHandler"}},
            # Below a warning Synapse writes down who asked for what. Nobody needs that.
            "root": {"level": "WARNING", "handlers": ["console"]},
        }
    ),
)
write(
    synapse / "homeserver.yaml",
    yaml.safe_dump(
        {
            "server_name": name,
            "public_baseurl": f"https://{name}/",
            "report_stats": False,
            "pid_file": "/run/synapse/synapse.pid",
            "signing_key_path": str(synapse / "signing.key"),
            "macaroon_secret_key": secret["macaroon-secret"],
            "form_secret": secret["form-secret"],
            "log_config": str(synapse / "log.yaml"),
            "media_store_path": "/var/lib/synapse/media",
            "listeners": [
                {
                    "port": 8008,
                    "bind_addresses": ["127.0.0.1"],
                    "type": "http",
                    "x_forwarded": True,
                    # openid is for the ticket service. Caddy doesn't pass it on.
                    "resources": [{"names": ["client", "openid"], "compress": False}],
                }
            ],
            "database": {
                "name": "psycopg2",
                "args": {"dbname": "synapse", "user": "synapse", "host": "/var/run/postgresql", "cp_min": 2, "cp_max": 10},
            },
            "caches": {"global_factor": 2.0 if int(memory) > 6000 else 0.5},
            # By invitation only.
            "enable_registration": True,
            "registration_requires_token": True,
            # A closed server: it speaks to no other.
            "federation_domain_whitelist": [],
            "trusted_key_servers": [],
            "suppress_key_server_warning": True,
            "allow_public_rooms_without_auth": False,
            # A name and picture are for people who share a chat. Otherwise anybody with an account here could
            # look up any address.
            "require_auth_for_profile_requests": True,
            "limit_profile_requests_to_users_who_share_rooms": True,
            # And an invitation would do the same: it would say in the inviter's chat what the invited person is called.
            "include_profile_data_on_invite": False,
            # Or whoever invites or removes somebody could write any words in the chat as that person's name.
            "allow_per_room_profiles": False,
            # For new passwords. The app asks for as many. Older ones go on working.
            "password_config": {"policy": {"enabled": True, "minimum_length": 10}},
            "encryption_enabled_by_default_for_room_type": "all",
            # Synapse's own limits, a little wider for people behind one address and for quick chats.
            # A wrong password still counts as Synapse has it: 3 tries, then one every 6 seconds.
            "rc_registration": {"per_second": 0.05, "burst_count": 20},
            "rc_login": {
                "address": {"per_second": 0.05, "burst_count": 20},
                "account": {"per_second": 0.05, "burst_count": 10},
            },
            # Two hundred in a row, and then one every two seconds. Everyone in the chat has to fetch and
            # keep what somebody writes, on a phone too.
            "rc_message": {"per_second": 0.5, "burst_count": 200},
            # What an admin deletes of others doesn't use up what they may write themselves.
            "rc_admin_redaction": {"per_second": 1, "burst_count": 200},
            "rc_joins": {"local": {"per_second": 0.5, "burst_count": 20}},
            # Whoever is new starts a chat with each of their colleagues. After ten, Synapse makes them wait a minute for each.
            "rc_room_creation": {"per_second": 0.05, "burst_count": 30},
            "rc_invites": {
                # A group can begin with so many people.
                "per_room": {"per_second": 0.3, "burst_count": 200},
                # Everybody uses this one up together. If it were tight, one person could see to it that nobody
                # else can invite somebody. So it's the next one that holds people back.
                "per_user": {"per_second": 10, "burst_count": 1000},
                "per_issuer": {"per_second": 0.1, "burst_count": 200},
            },
            # A phone that loses its connection leaves the call by itself.
            # The app asks for half a minute. Nothing else is sent later, see nacre_events.py.
            "max_event_delay_duration": "1m",
            # Messages and files are here only until everyone has them. The history lives on the phones.
            "redaction_retention_period": "1d",
            "retention": {
                "enabled": True,
                "default_policy": {"min_lifetime": "1d", "max_lifetime": keep},
                "allowed_lifetime_min": "1d",
                "allowed_lifetime_max": keep,
                "purge_jobs": [{"interval": os.environ.get("NACRE_PURGE_EVERY", "6h")}],
            },
            # Once everyone has deleted a chat, `retention` no longer sees it.
            "forgotten_room_retention_period": "1d",
            "media_retention": {"local_media_lifetime": keep, "remote_media_lifetime": keep},
            # Addresses and devices of people are forgotten after a week.
            "user_ips_max_age": "7d",
            # A preview would tell the server which links people send.
            "url_preview_enabled": False,
            "presence": {"enabled": False},
            "max_upload_size": "100M",
            # Synapse looks at the sign-in when the last byte of a file is there. Its own 5 minutes are
            # over by then for a film on a slow line, and the app would begin again, for ever. Longer
            # than Caddy waits for a file (read_body).
            "refreshable_access_token_lifetime": "35m",
            # So much of the disk may one person fill in a day, and in the time that files stay.
            "media_upload_limits": [
                {"time_period": "1d", "max_size": max(disk // 50, 10**9)},
                {"time_period": keep, "max_size": max(disk // 10, 3 * 10**9)},
            ],
            # The app never asks for small versions of pictures, and to make them Synapse would have to
            # open what people upload.
            "thumbnail_sizes": [],
            # In nacre_events.py, beside this file.
            "modules": [{"module": "nacre_events.Events", "config": {}}],
            "experimental_features": {"msc3266_enabled": True, "msc4222_enabled": True},
        },
        sort_keys=False,
    ),
    "synapse",
)

write(
    "/etc/nacre/livekit.yaml",
    yaml.safe_dump(
        {
            "port": 7880,
            "bind_addresses": ["127.0.0.1"],
            "rtc": {"tcp_port": 7881, "udp_port": 7882, "node_ip": ip, "use_external_ip": False,
                    # Without one of its own it sends people to Twilio and Google for that.
                    "stun_servers": [f"{turn}:3478"]},
            "keys": {"nacre": secret["livekit-secret"]},
            # For networks that only let web pages through: nginx takes port 443 and passes it on.
            "turn": {
                "enabled": True,
                "domain": turn,
                "udp_port": 3478,
                "tls_port": 5349,
                "external_tls": True,
                "relay_range_start": 30000,
                "relay_range_end": 39999,
                # It passes calls on to this server and to no other address.
                "deny_peer_cidrs": [
                    *map(str, ipaddress.ip_network("0.0.0.0/0").address_exclude(ipaddress.ip_network(ip))),
                    "::/0",
                ],
            },
            "room": {"empty_timeout": 60, "departure_timeout": 20},
            "logging": {"level": "warn"},
        },
        sort_keys=False,
    ),
    "livekit",
)
write(
    "/etc/nacre/ticket.env",
    f"MATRIX_SERVER_NAME={name}\nMATRIX_URL=http://127.0.0.1:8008\nLIVEKIT_URL=wss://{name}/livekit\n"
    f"LIVEKIT_KEY=nacre\nLIVEKIT_SECRET={secret['livekit-secret']}\nLISTEN=127.0.0.1:8090\n",
    "nacre-ticket",
)

for file, target in {"nginx.conf": "/etc/nginx/nginx.conf", "Caddyfile": "/etc/nacre/Caddyfile"}.items():
    text = (here / file).read_text().replace("@NAME@", name).replace("@TURN@", turn)
    if not Path("/proc/net/if_inet6").exists():
        # nginx doesn't start with an address that this machine can't have.
        text = text.replace("    listen [::]:443;\n", "")
    write(target, text)
