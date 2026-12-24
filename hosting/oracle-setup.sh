#!/bin/bash
# For the box "cloud-init script" when a server is created on Oracle's site (Ubuntu 24.04, Arm).
# It holds no secrets. It fetches the branch `deployment` and lets nacre-update do the rest, the same
# way as every later update: only what passed the tests on GitHub gets installed.
#
# With yes after the = you accept the terms of Let's Encrypt: https://letsencrypt.org/repository/
terms=

# What it does shows in the server's console on Oracle's site as well.
exec > >(tee -a /var/log/nacre-setup.log /dev/console > /dev/null 2>&1) 2>&1
export HOME=/root DEBIAN_FRONTEND=noninteractive
mkdir -p /etc/nacre
echo "NACRE_LETSENCRYPT_TERMS=$terms" >> /etc/nacre/answers
. /etc/nacre/answers
for _ in $(seq 10); do
  apt-get -o DPkg::Lock::Timeout=600 update -q && apt-get -o DPkg::Lock::Timeout=600 install -yq git curl python3 ca-certificates && break
  sleep 20
done
# Again every ten minutes until it's through, for example when the ports get opened later.
for _ in $(seq "${NACRE_TRIES:-50}"); do
  rm -rf /root/nacre-first
  git clone -q --depth 1 -b deployment "${NACRE_SOURCE:-https://github.com/ORION2809/PQC}" /root/nacre-first &&
    /root/nacre-first/hosting/server/nacre-update
  [ -s /var/lib/nacre/version ] && break
  sleep "${NACRE_PAUSE:-600}"
done
rm -rf /root/nacre-first
