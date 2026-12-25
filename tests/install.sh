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
  curl --fail-with-body -sS -b cookies -c cookies -X "$method" -H 'content-type: application/json' "$@" "$PANEL/api$path"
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
  curl -kfsS -m 5 --resolve site.localhost:8443:127.0.0.1 https://site.localhost:8443/ -o /dev/null
}

check_visits() {
  echo "$(wc -l <visits) visits, and these failed:"
  cat failures
  [ ! -s failures ] && [ "$(wc -l <visits)" -gt 5 ]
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
# Two that are made below from this one. The panel only asks once a day.
NEWER="$(echo "$THIS" | tr 0-9 9)"
BROKEN="${NEWER%9}8"
echo "[{\"tag_name\":\"v$NEWER\"},{\"tag_name\":\"v$BROKEN\"}]" >releases/api.json

# The machines of CI can need their own port 443 to reach GitHub.
PORTS='--http-port 8080 --https-port 8443'
mkdir -p /etc/systemd/system/plainship.service.d
cat >/etc/systemd/system/plainship.service.d/override.conf <<END
[Service]
ExecStart=
ExecStart=/usr/local/bin/plainship serve --data $DATA $PORTS
Environment=PLAINSHIP_RELEASES_API=$PLAINSHIP_RELEASES/api.json
END
mkdir -p /etc/systemd/system/plainship-upgrade.service.d
cat >/etc/systemd/system/plainship-upgrade.service.d/override.conf <<END
[Service]
Environment=PLAINSHIP_RELEASES=$PLAINSHIP_RELEASES
END

# The installer came in 0.9.0. What is older ran like any other program.
OLD=
if [ "$BEFORE" = 0.5.0 ]; then
  step "Run $BEFORE, which had no installer"
  curl -fsSL "https://github.com/guimilreu/Plainship/releases/download/v$BEFORE/$NAME" | tar -xz
  mv plainship before
  ./before serve --data "$DATA" $PORTS 2>log &
  OLD=$!
else
  step "Install $BEFORE"
  env -u PLAINSHIP_RELEASES sh "$HERE/install.sh" "$BEFORE"
  journalctl -u plainship -o cat >log
  # Since 1.0.2, only root gets the link.
  grep -q setup= log || cat "$DATA/setup-link" >>log
fi
wait_for 'the setup link' "grep -c setup= log" 1
TOKEN="$(sed -n 's/.*setup=//p' log)"
api POST /setup -d "{\"token\":\"$TOKEN\",\"email\":\"ana@example.com\",\"password\":\"a long enough password\"}"
api POST /apps -d '{"name":"notes","database":"postgres","version":"17","memory_mb":256}'
wait_for 'the database' 'state notes' running
docker exec "$(docker ps -q --filter name=plainship-notes-)" psql -qU postgres -c 'CREATE TABLE lines AS SELECT generate_series(1, 1000)' app
api POST /apps -d '{"name":"site","image":"nginx:1.29-alpine","memory_mb":64}'
wait_for 'the app' 'state site' running
SITE="$(docker ps -q --filter name=plainship-site-)"
api POST /apps/site/domains -d '{"domain":"site.localhost"}'
wait_for 'the domain' 'visit && echo yes' yes
while true; do
  if visit 2>>failures; then echo >>visits; fi
  sleep 0.05
done &
VISITOR=$!

step "Go from $BEFORE to $THIS, with someone visiting an app"
if [ -n "$OLD" ]; then
  kill "$OLD"
  wait "$OLD" || true
  sh "$HERE/install.sh"
else
  plainship upgrade
fi
[ "$(plainship version)" = "$THIS" ]
wait_for 'the new version' version "$THIS"
wait_for 'the database' 'state notes' running
[ "$(rows)" = 1000 ]
[ "$(docker ps -q --filter name=plainship-site-)" = "$SITE" ] # It never stopped.
[ "$(systemctl show plainship -p User --value)" = plainship ]
[ "$(stat -c %U:%a "$DATA")" = plainship:700 ]
check_visits
systemd-analyze security plainship --no-pager | tail -1

step 'Deploy something with the service, which has fewer rights'
api POST /apps/site/restart
sleep 1
wait_for 'the app' 'state site' running
api POST /apps -d '{"name":"code","repo":"docker/welcome-to-docker","branch":"","root_dir":"","memory_mb":256}'
wait_for 'the build' 'state code' running
# The old one stays for a while, to finish what it was doing.
wait_for 'the old version to leave' 'docker ps -q --filter name=plainship-site- | wc -l' 1
SITE="$(docker ps -q --filter name=plainship-site-)"
BUILDER="$(docker ps -q --filter name=plainship-builder-)"
docker inspect -f '{{.HostConfig.SecurityOpt}}' "$BUILDER"
[ "$(docker inspect -f '{{.HostConfig.Privileged}} {{.Config.User}}' "$BUILDER")" = 'false 1000:1000' ]

if [ "$BEFORE" = 1.0.0 ] || [ "$BEFORE" = 1.0.1 ] || [ "$BEFORE" = 1.0.2 ]; then
  step "Back to $BEFORE, which must leave the new containers alone"
  plainship revert
  [ "$(plainship version)" = "$BEFORE" ]
  [ ! -e /etc/systemd/system/plainship-upgrade.path ] # It knows nothing about it.
  wait_for 'the earlier version' version "$BEFORE"
  sleep 20
  wait_for 'the database' 'state notes' running
  wait_for 'the build' 'state code' running
  [ "$(rows)" = 1000 ]
  [ "$(docker ps -q --filter name=plainship-site-)" = "$SITE" ]
  plainship upgrade
  wait_for 'the new version' version "$THIS"
fi

step 'An upgrade that does not start goes back on its own'
# Every text keeps its length, so that the binary stays whole. A short text would
# not work, because the compiler can turn it into instructions.
PATTERN="$(echo "$THIS" | sed 's/\./\\./g')"
LC_ALL=C sed "s/$PATTERN/$BROKEN/g; s/FROM users/FROM uzers/g" this-version >broken
grep -q 'FROM uzers' broken
publish "$BROKEN" broken
if plainship upgrade; then
  echo 'It should have failed.'
  exit 1
fi
[ "$(plainship version)" = "$THIS" ]
[ "$(running)" = "$THIS" ]
wait_for 'the panel' version "$THIS"
[ "$(docker ps -q --filter name=plainship-site-)" = "$SITE" ]

step 'An upgrade that works, and the way back'
LC_ALL=C sed "s/$PATTERN/$NEWER/g" this-version >newer
publish "$NEWER" newer
plainship upgrade
[ "$(running)" = "$NEWER" ]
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
[ ! -e "$DATA/plainship.db.newer" ]

step 'The way back from a version that stores things in another way'
plainship upgrade
api POST /apps -d '{"name":"later","image":"nginx:1.29-alpine","memory_mb":64}'
wait_for 'the app' 'state later' running
python3 - "$DATA/plainship.db" <<'END'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1], timeout=30)
db.execute("INSERT INTO _sqlx_migrations VALUES (9999, 'later', '2026-01-01', 1, x'00', 0)")
db.commit()
END
plainship revert
[ "$(running)" = "$THIS" ]
wait_for 'the panel' version "$THIS"
[ -e "$DATA/plainship.db.newer" ]
[ "$(state later)" = "" ] # It came after the copy.
wait_for 'the database' 'state notes' running
[ "$(rows)" = 1000 ]
[ "$(docker ps -q --filter name=plainship-site-)" = "$SITE" ]
check_visits
kill "$VISITOR"
VISITOR=

step 'The panel asks for another version, and has no rights of its own'
# ask <what> <how it ends>
ask() {
  api POST /upgrade -d "$1"
  wait_for 'the answer' "api GET /upgrade | jq -r .report.state" "$2"
}
[ "$(api GET /upgrade | jq -r .managed)" = true ]
ask "{\"version\":\"$BROKEN\"}" failed
api GET /upgrade | jq -r .report.error | grep uzers
[ "$(running)" = "$THIS" ]
ask "{\"version\":\"$NEWER\"}" succeeded
[ "$(running)" = "$NEWER" ]
[ "$(systemctl show plainship -p User --value)" = plainship ]
[ "$(api GET /upgrade | jq -r .previous)" = "$THIS" ]
ask '{"revert":true}' succeeded
[ "$(running)" = "$THIS" ]
[ "$(api GET /upgrade | jq -r .previous)" = null ]
[ "$(rows)" = 1000 ]
[ "$(docker ps -q --filter name=plainship-site-)" = "$SITE" ]

step 'Someone who took over the panel cannot ask for anything else'
echo "upgrade $NEWER" >"$WORK/not-yours"
as_panel() {
  runuser -u plainship -- sh -c "$1"
  wait_for 'someone to read it' 'ls /run/plainship | wc -l' 0
  wait_for 'the end of it' 'systemctl is-active plainship-upgrade' failed
  [ "$(running)" = "$THIS" ]
  systemctl reset-failed plainship-upgrade
}
as_panel "ln -s '$WORK/not-yours' /run/plainship/request"
[ "$(cat "$WORK/not-yours")" = "upgrade $NEWER" ]
as_panel "echo 'upgrade $THIS' >/run/plainship/next && mv /run/plainship/next /run/plainship/request"
as_panel "echo 'upgrade $NEWER; touch $WORK/taken' >/run/plainship/next && mv /run/plainship/next /run/plainship/request"
[ ! -e "$WORK/taken" ]
if runuser -u plainship -- sh -c 'echo {} >/run/plainship-upgrade/report'; then
  echo 'Only root should write there.'
  exit 1
fi

step 'A damaged download changes nothing'
echo damaged >>"releases/download/v$NEWER/$NAME"
if plainship upgrade; then exit 1; fi
if sh "$HERE/install.sh"; then exit 1; fi
[ "$(version)" = "$THIS" ]

step 'A new password'
PASSWORD="$(plainship reset-password | sed -n 's/^  //p')"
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

step 'A new server, where only root gets the setup link'
systemctl disable --now plainship plainship-upgrade.path
docker ps -aq | xargs docker rm -f >/dev/null
rm -rf /var/lib/plainship /usr/local/bin/plainship /etc/systemd/system/plainship.service \
  /etc/systemd/system/plainship-upgrade.path /etc/systemd/system/plainship-upgrade.service
systemctl daemon-reload
SINCE="$(date '+%Y-%m-%d %H:%M:%S')"
./this-version install >said
cat said
LINK="$(grep -o 'http.*#setup=.*' said)"
[ "$(cat "$DATA/setup-link")" = "$LINK" ]
[ "$(stat -c %U:%a "$DATA/setup-link")" = plainship:600 ]
if journalctl -u plainship --since "$SINCE" -o cat | grep 'setup='; then
  echo 'The journal should not have the link.'
  exit 1
fi
rm cookies
api POST /setup -d "{\"token\":\"${LINK##*=}\",\"email\":\"ana@example.com\",\"password\":\"a long enough password\"}"
[ ! -e "$DATA/setup-link" ]
[ "$(version)" = "$THIS" ]
echo
echo 'Everything works.'
