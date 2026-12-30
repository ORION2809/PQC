#!/bin/bash
# Tells Bing, Yandex, Seznam, Naver and the other IndexNow engines about every page of the site.
# Run it from any computer after a page is added or changed. No account needed. 200 or 202 means accepted.
set -e
SITE=${1:-https://orion2809.github.io/PQC}   # for the front page: tell-search-engines.sh https://orion2809.github.io (no slash at the end)
HOST=$(echo "$SITE" | cut -d/ -f3)
KEY=0155590a3994142e7c3910c79fe4c154
URLS=$(curl -fsS "$SITE/sitemap.xml" | grep -o '<loc>[^<]*' | sed 's/<loc>//; s/.*/"&"/' | paste -sd, -)
curl -sS -o /dev/null -w 'IndexNow answered %{http_code}\n' -X POST https://api.indexnow.org/indexnow \
  -H 'Content-Type: application/json; charset=utf-8' \
  -d "{\"host\":\"$HOST\",\"key\":\"$KEY\",\"keyLocation\":\"$SITE/$KEY.txt\",\"urlList\":[$URLS]}"
