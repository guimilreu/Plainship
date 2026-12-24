#!/bin/sh
# Installs, breaks, upgrades, and reverts Plainship on this machine, which must
# be one that can be thrown away. CI runs it on a new virtual machine:
#
#   sudo tests/install.sh <the archive of this version> <the version before>

set -eu

ARCHIVE="$(realpath "$1")"
BEFORE="$2"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
NAME="$(basename "$ARCHIVE")"
PANEL=http://127.0.0.1:4600
DATA=/var/lib/plainship
WORK="$(mktemp -d)"
cd "$WORK"

[ ! -e "$DATA" ] || { echo "There is a Plainship on this machine."; exit 1; }

step() {
  echo
  echo "== $1"
}

api() {
  method="$1"
  path="$2"
  shift 2
  curl -fsS -b cookies -c cookies -X "$method" -H 'content-type: application/json' "$@" "$PANEL/api$path"
}

wait_for() {
  for _ in $(seq 1 120); do
    if [ "$(eval "$2" 2>/dev/null)" = "$3" ]; then return; fi
    sleep 1
  done
  echo "Timed out waiting for $1. The last answer was: $(eval "$2" 2>&1)"
  journalctl -u plainship -o cat -n 50 --no-pager
  exit 1
}

state() {
  # The first line of the live overview has every app.
  curl -fsS -N -m 2 -b cookies "$PANEL/api/live" 2>/dev/null | grep -m1 '^data:' | sed 's/^data: //' |
    jq -r --arg name "$1" '.apps[] | select(.name == $name) | .state'
}

rows() {
  docker exec "$(docker ps -q --filter "name=plainship-notes-")" psql -U postgres -tAc 'SELECT count(*) FROM lines' app
}

# Asks the program that runs. The version in the panel is part of its
# instructions, so the versions made below cannot change it.
running() {
  "/proc/$(systemctl show plainship -p MainPID --value)/exe" version
}

version() {
  api GET /panel | jq -r .version
}

visit() {
  curl -kfsS -m 5 --resolve site.localhost:443:127.0.0.1 https://site.localhost/ -o /dev/null
}

# publish <version> <binary>
publish() {
  mkdir -p "releases/download/v$1"
  cp "$2" plainship
  tar -czf "releases/download/v$1/$NAME" plainship
  rm plainship
  (cd "releases/download/v$1" && sha256sum "$NAME" >SHA256SUMS)
  mkdir -p releases/latest
  ln -sfn "../download/v$1" releases/latest/download
}

mkdir releases
python3 -m http.server --bind 127.0.0.1 --directory releases 8099 >/dev/null 2>&1 &
SERVER=$!
trap 'kill "$SERVER" $VISITOR' EXIT
VISITOR=
export PLAINSHIP_RELEASES=http://127.0.0.1:8099

tar -xzf "$ARCHIVE"
mv plainship this-version
THIS="$(./this-version version)"
publish "$THIS" this-version

step "Data from $BEFORE, without the installer"
curl -fsSL "https://github.com/guimilreu/Plainship/releases/download/v$BEFORE/$NAME" | tar -xz
mv plainship before
./before serve --data "$DATA" 2>log &
OLD=$!
wait_for 'the setup link' "grep -c setup= log" 1
TOKEN="$(sed -n 's/.*setup=//p' log)"
api POST /setup -d "{\"token\":\"$TOKEN\",\"email\":\"ana@example.com\",\"password\":\"a long enough password\"}"
api POST /apps -d '{"name":"notes","database":"postgres","version":"17","memory_mb":256}'
wait_for 'the database' 'state notes' running
docker exec "$(docker ps -q --filter name=plainship-notes-)" psql -qU postgres -c 'CREATE TABLE lines AS SELECT generate_series(1, 1000)' app
api POST /apps -d '{"name":"site","image":"nginx:1.29-alpine","memory_mb":64}'
wait_for 'the app' 'state site' running
SITE="$(docker ps -q --filter name=plainship-site-)"
kill "$OLD"
wait "$OLD" || true

step "Install $THIS over it"
sh "$HERE/install.sh"
wait_for 'the new version' version "$THIS"
wait_for 'the database' 'state notes' running
[ "$(rows)" = 1000 ]
[ "$(docker ps -q --filter name=plainship-site-)" = "$SITE" ] # It never stopped.
[ "$(systemctl show plainship -p User --value)" = plainship ]
[ "$(stat -c %U:%a "$DATA")" = plainship:700 ]
systemd-analyze security plainship --no-pager | tail -1

step 'Deploy something with the service, which has fewer rights'
api POST /apps/site/restart
sleep 1
wait_for 'the app' 'state site' running
SITE="$(docker ps -q --filter name=plainship-site-)"
api POST /apps -d '{"name":"code","repo":"docker/welcome-to-docker","branch":"","root_dir":"","memory_mb":256}'
wait_for 'the build' 'state code' running

step 'An upgrade that does not start goes back on its own'
# The same length, so that the binary stays whole. A short text would not work,
# because the compiler can turn it into instructions.
LC_ALL=C sed "s/$(echo "$THIS" | sed 's/\./\\./g')/9.9.8/g; s/FROM users/FROM uzers/g" this-version >broken
grep -q 'FROM uzers' broken
publish 9.9.8 broken
if plainship upgrade; then
  echo 'It should have failed.'
  exit 1
fi
[ "$(plainship version)" = "$THIS" ]
[ "$(running)" = "$THIS" ]
wait_for 'the panel' version "$THIS"
[ "$(docker ps -q --filter name=plainship-site-)" = "$SITE" ]

step 'An upgrade that works, and the way back, with someone visiting an app'
api POST /apps/site/domains -d '{"domain":"site.localhost"}'
wait_for 'the domain' 'visit && echo yes' yes
while true; do
  if visit 2>>failures; then echo >>visits; fi
  sleep 0.05
done &
VISITOR=$!
LC_ALL=C sed "s/$(echo "$THIS" | sed 's/\./\\./g')/9.9.9/g" this-version >newer
publish 9.9.9 newer
plainship upgrade
[ "$(running)" = 9.9.9 ]
wait_for 'the panel' version "$THIS"
plainship upgrade | grep 'already installed'
plainship revert
[ "$(running)" = "$THIS" ]
wait_for 'the panel' version "$THIS"
if plainship revert; then
  echo 'There was nothing to go back to.'
  exit 1
fi
[ "$(rows)" = 1000 ]
[ "$(docker ps -q --filter name=plainship-site-)" = "$SITE" ]
kill "$VISITOR"
VISITOR=
echo "$(wc -l <visits) visits, and these failed:"
cat failures
[ ! -s failures ]

step 'A damaged download changes nothing'
echo damaged >>"releases/download/v9.9.9/$NAME"
if plainship upgrade; then exit 1; fi
if sh "$HERE/install.sh"; then exit 1; fi
[ "$(version)" = "$THIS" ]

step 'A new password'
PASSWORD="$(plainship reset-password | tail -1 | tr -d ' ')"
if api GET /panel; then
  echo 'The old session should have ended.'
  exit 1
fi
api POST /sign-in -d "{\"email\":\"ana@example.com\",\"password\":\"$PASSWORD\"}"
[ "$(version)" = "$THIS" ]

step 'Memory of the panel, with 20 apps'
for number in $(seq 1 17); do # There are three already.
  api POST /apps -d "{\"name\":\"app-$number\",\"image\":\"nginx:1.29-alpine\",\"memory_mb\":64}"
done
wait_for 'the apps' 'curl -fsS -N -m 2 -b cookies "$PANEL/api/live" 2>/dev/null | grep -m1 "^data:" |
  sed "s/^data: //" | jq "[.apps[] | select(.state == \"running\")] | length"' 20
sleep 120
MEMORY="$(ps -o rss= -C plainship | awk '{ total += $1 } END { printf "%d", total / 1024 }')"
echo "$MEMORY MB"
[ "$MEMORY" -lt 50 ]
echo
echo 'Everything works.'
