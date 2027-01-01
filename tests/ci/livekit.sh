#!/bin/bash
# The media server for the tests, and no other file than the one that was looked at when this was written.
set -eu
curl -fsSL --retry 5 --retry-all-errors -o /tmp/livekit.tar.gz https://github.com/livekit/livekit/releases/download/v1.14.1/livekit_1.14.1_linux_amd64.tar.gz
echo "29343c0fec9fd0ef87e68fd339eb7aae4b8c9c22217db7b5695bb0290f91eb54  /tmp/livekit.tar.gz" | sha256sum --check --strict --quiet
sudo tar xzf /tmp/livekit.tar.gz -C /usr/local/bin livekit-server
