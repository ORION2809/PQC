#!/bin/bash
# apt.sh PACKAGE...: installs them on one of GitHub's machines. The nearest of Ubuntu's servers can be
# so slow that the test has no time left, so after four minutes another one is asked for the rest.
mirrors=/etc/apt/apt-mirrors.txt
[ -f $mirrors ] && near=$(cat $mirrors)
for from in near far near far; do
  if [ -f $mirrors ]; then
    if [ $from = far ]; then echo "http://archive.ubuntu.com/ubuntu/"; else echo "$near"; fi | sudo tee $mirrors > /dev/null
  fi
  # What is there already stays there for the next try.
  sudo timeout -k 10 240 sh -c 'apt-get update -q && apt-get install -qy --download-only "$@"' - "$@" &&
    sudo apt-get install -qy "$@" && exit 0
  echo "The packages didn't come from the $from server in time."
done
exit 1
