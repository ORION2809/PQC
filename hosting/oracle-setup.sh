#!/bin/bash
# For the box "cloud-init script" when a server is created on Oracle's site (Ubuntu 26.04, Arm).
# It fetches one exact version of this repository and sets the server up. It holds no secrets.
#
# With this line you accept the terms of Let's Encrypt: https://letsencrypt.org/repository/
export NACRE_LETSENCRYPT_TERMS=
version=@VERSION@

# What it does shows in the server's console on Oracle's site as well.
exec > >(tee -a /var/log/nacre-setup.log /dev/console > /dev/null 2>&1) 2>&1
set -eu
export HOME=/root
for try in 1 2 3 4 5; do
  apt-get -o DPkg::Lock::Timeout=600 update -q && apt-get -o DPkg::Lock::Timeout=600 install -yq git ca-certificates && break
  sleep 20
done
mkdir -p /opt/nacre
cd /opt/nacre
git init -q
git fetch -q --depth 1 https://github.com/ORION2809/PQC "$version"
git checkout -q --force FETCH_HEAD
exec hosting/server/install.sh
