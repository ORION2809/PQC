#!/bin/bash
# Puts the front page of the address https://orion2809.github.io/ online. Free. Run it on the Mac, signed in to GitHub (gh) as ORION2809.
# It makes one public repository, ORION2809.github.io, and fills it with the public branch `root-site` of ORION2809/PQC.
# The website at /PQC/ is a repository of its own and isn't touched. Running it again is safe: it brings the page up to date.
set -euo pipefail
OWNER=ORION2809; REPO=$OWNER/$OWNER.github.io; TOP=https://orion2809.github.io
me=$(gh api user --jq .login)
[ "$me" = "$OWNER" ] || { echo "STOP: gh is signed in as $me. This needs $OWNER (gh auth switch)."; exit 1; }
work=$(mktemp -d); trap 'rm -rf -- "$work"' EXIT
git clone -q --depth 1 -b root-site https://github.com/$OWNER/PQC.git "$work/page"
for f in index.html robots.txt sitemap.xml favicon.ico icon-192.png google36a2b5a983fcdf0d.html 0155590a3994142e7c3910c79fe4c154.txt; do
  [ -s "$work/page/$f" ] || { echo "STOP: $f is missing on the branch root-site."; exit 1; }
done
if gh api "repos/$REPO" --silent 2>/dev/null; then
  echo "The repository is there already."
  git clone -q "https://github.com/$REPO.git" "$work/site"
  if git -C "$work/site" rev-parse -q --verify HEAD >/dev/null && ! grep -q 'site/root.mjs' "$work/site/README.md" 2>/dev/null; then
    echo "STOP: $REPO holds something else. Nothing was changed."; exit 1
  fi
else
  gh repo create "$REPO" --public --description "The front page of Nacre Chat, an open-source app for post-quantum encrypted chats and calls" --homepage "$TOP/PQC/"
  git init -q -b main "$work/site"; git -C "$work/site" remote add origin "https://github.com/$REPO.git"
fi
cd "$work/site"
git rev-parse -q --verify HEAD >/dev/null || git symbolic-ref HEAD refs/heads/main
git rm -rqf --ignore-unmatch . >/dev/null
cp -R "$work/page/." "$work/copy/" 2>/dev/null || { mkdir "$work/copy"; cp -R "$work/page/." "$work/copy/"; }
rm -rf -- "$work/copy/.git"
cp -R "$work/copy/." .
git add -A
if git diff --cached --quiet; then echo "Nothing new to send."; else
  git -c user.name="$OWNER" -c user.email="$OWNER@users.noreply.github.com" commit -q -m "The front page of Nacre Chat

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
  git -c credential.helper= -c credential.helper='!gh auth git-credential' push -q origin HEAD:main
fi
# A repository with this name gets its page by itself. If not, this switches it on.
gh api "repos/$REPO/pages" --silent 2>/dev/null || gh api -X POST "repos/$REPO/pages" -f 'source[branch]=main' -f 'source[path]=/' --silent || true
echo "Waiting for the page (up to five minutes) ..."
for _ in $(seq 30); do curl -fsS "$TOP/" 2>/dev/null | grep -q '<h1>Nacre Chat</h1>' && break; sleep 10; done
bad=0
say() { if [ "$2" = ok ]; then echo "ok   $1"; else echo "BAD  $1"; bad=1; fi; }
has() { curl -fsS "$TOP/$1" 2>/dev/null | grep -q "$2" && echo ok || echo no; }
say "front page"             "$(has '' '<h1>Nacre Chat</h1>')"
say "name for Google"        "$(has '' '"@type":"WebSite"')"
say "robots.txt"             "$(has robots.txt 'PQC/sitemap.xml')"
say "site map"               "$(has sitemap.xml '<loc>https://orion2809.github.io/</loc>')"
say "Search Console file"    "$(has google36a2b5a983fcdf0d.html 'google-site-verification')"
say "IndexNow key"           "$(has 0155590a3994142e7c3910c79fe4c154.txt 0155590a3994142e7c3910c79fe4c154)"
for i in favicon.ico icon-192.png; do say "$i" "$(curl -fsSI "$TOP/$i" 2>/dev/null | grep -qi 'content-type: image/' && echo ok || echo no)"; done
say "website still there"    "$(has PQC/ 'Nacre Chat')"
say "its Search Console file" "$(has PQC/google36a2b5a983fcdf0d.html 'google-site-verification')"
[ $bad = 0 ] && echo "ALL GOOD. Next: README-FOR-THE-MAC.md, step 2." || { echo "Something is missing, see BAD above."; exit 1; }
