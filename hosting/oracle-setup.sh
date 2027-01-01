#!/bin/bash
# For the box "cloud-init script" when a server is created on Oracle's site (Ubuntu 24.04, Arm), and
# what hosting/oracle-machine.py puts there, with the blanks below filled in.
# It holds no secrets. It fetches the branch `deployment` and runs its nacre-update, which does the rest, the
# same way as every later update: what gets installed has passed the tests on GitHub.
#
# With yes after the = you accept the terms of Let's Encrypt: https://letsencrypt.org/repository/
terms=
# Your own names for the server and for calls, or empty for names made of the public address.
name=
turn=
# The public address, or empty to ask the internet which one it is.
ip=

# What it does shows in the server's console on Oracle's site as well.
exec > >(tee -a /var/log/nacre-setup.log /dev/console > /dev/null 2>&1) 2>&1
export HOME=/root DEBIAN_FRONTEND=noninteractive
mkdir -p /etc/nacre
{
  # On a second machine the answers of the first one can lie here already.
  [ -z "$terms" ] || echo "NACRE_LETSENCRYPT_TERMS=$terms"
  [ -z "$name" ] || echo "NACRE_NAME=$name"
  [ -z "$turn" ] || echo "NACRE_TURN_NAME=$turn"
  [ -z "$ip" ] || echo "NACRE_IP=$ip"
} >> /etc/nacre/answers
. /etc/nacre/answers
# The public address can arrive a minute after the machine, so this keeps trying for ten.
for _ in $(seq 30); do
  # If the machine went off in the middle the first time.
  dpkg --force-confold --configure -a
  apt-get -o DPkg::Lock::Timeout=600 update -q && apt-get -o DPkg::Lock::Timeout=600 install -yq git curl python3 ca-certificates && break
  sleep 20
done
# Looks every minute until the branch has passed its tests. After a try that failed it waits ten
# minutes, for example until the ports are open. It doesn't give up: nobody is there to start it again.
for _ in $(seq "${NACRE_TRIES:-1000000}"); do
  pause=60
  rm -rf /root/nacre-first
  git clone -q --depth 1 -b deployment "${NACRE_SOURCE:-https://github.com/ORION2809/PQC}" /root/nacre-first &&
    { /root/nacre-first/hosting/server/nacre-update || pause=600; }
  [ -s /var/lib/nacre/version ] && break
  sleep "${NACRE_PAUSE:-$pause}"
done
rm -rf /root/nacre-first
