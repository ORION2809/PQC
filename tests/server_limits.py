#!/usr/bin/env python3
"""What the server gives strangers, and what it does when someone asks for too much.

Runs as root on the clean machine of .github/workflows/server.yml, and comes in the way the app does."""

import http.client
import json
import secrets
import socket
import ssl
import subprocess
import sys

NAME = open("/etc/nacre/name").read().strip()
CLIENT = "/_matrix/client/v3"
TLS = ssl.create_default_context()


class Way(http.client.HTTPSConnection):
    def connect(self):
        self.sock = TLS.wrap_socket(socket.create_connection(("127.0.0.1", 443), 60), server_hostname=NAME)


def ask(method, path, body=None, token=None):
    way = Way(NAME)
    data = body if isinstance(body, bytes) else None if body is None else json.dumps(body)
    words = {"Content-Type": "image/png" if isinstance(body, bytes) else "application/json"}
    if token:
        words["Authorization"] = f"Bearer {token}"
    try:
        way.request(method, path, data, words)
        answer = way.getresponse()
        text = answer.read()
    except (BrokenPipeError, ConnectionResetError, ssl.SSLError):
        return 413, {}  # It closed the door in the middle of something too big.
    try:
        return answer.status, json.loads(text)
    except ValueError:
        return answer.status, text


def fits(truth, words, found=""):
    print("ok  " if truth else "FAIL", words, "" if truth else found)
    if not truth:
        sys.exit(1)


def person(name, password="a long pass phrase"):
    base = {"username": f"{name}{secrets.token_hex(3)}", "password": password}
    status, answer = ask("POST", f"{CLIENT}/register", base)
    if status != 401:
        return status, answer
    code = subprocess.run(["nacre-invite"], check=True, capture_output=True, text=True).stdout.strip()
    for step in ({"type": "m.login.registration_token", "token": code}, {"type": "m.login.dummy"}):
        status, answer = ask("POST", f"{CLIENT}/register", base | {"auth": step | {"session": answer["session"]}})
    return status, answer


(_, ann), (_, ben) = person("ann"), person("ben")
fits("access_token" in ann and "access_token" in ben, "two people have accounts", [ann, ben])
status, answer = person("short", "too short")
fits(answer.get("errcode") == "M_PASSWORD_TOO_SHORT", "a new password has ten characters or more", answer)

profile = f"{CLIENT}/profile/{ben['user_id']}"
fits(ask("GET", profile)[0] == 401, "a name and picture aren't for strangers")
fits(ask("GET", profile, token=ann["access_token"])[0] == 403, "nor for people without a chat with that person")
_, room = ask("POST", f"{CLIENT}/createRoom", {"invite": [ben["user_id"]]}, ann["access_token"])
ask("POST", f"{CLIENT}/join/{room['room_id'].replace('!', '%21')}", {}, ben["access_token"])
fits(ask("GET", profile, token=ann["access_token"])[0] == 200, "but for people who share one")
fits(ask("GET", f"{CLIENT}/register/available?username=ann")[0] == 404, "nobody is told which names are taken")
fits(ask("POST", f"{CLIENT}/pushers/set", {}, ann["access_token"])[0] == 404, "the server calls no other computer")

subprocess.run(["nacre-check"], check=True)
