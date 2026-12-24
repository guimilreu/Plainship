#!/bin/sh
# Installs Plainship as a service, or upgrades it.
#
#   curl -fsSL https://github.com/guimilreu/Plainship/releases/latest/download/install.sh | sudo sh
#
# For a certain version, add its number: ... | sudo sh -s 0.9.0

set -eu

fail() {
  echo "error: $1" >&2
  exit 1
}

warn_about_port() {
  if command -v ss >/dev/null && [ -n "$(ss -Hltn "sport = :$1")" ]; then
    echo "Something else already uses port $1. Domains only work after you stop it."
  fi
}

# Everything is in a function, so that half of a download does nothing.
main() {
  [ "$(uname -s)" = Linux ] || fail 'Plainship runs on Linux.'
  [ "$(id -u)" = 0 ] || fail 'Run this as root, with sudo.'
  [ -d /run/systemd/system ] || fail 'This needs a system with systemd.'
  case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) fail "There is no Plainship for $(uname -m)." ;;
  esac
  for tool in curl tar sha256sum; do
    command -v "$tool" >/dev/null || fail "Install $tool first."
  done

  releases="${PLAINSHIP_RELEASES:-https://github.com/guimilreu/Plainship/releases}"
  if [ $# -gt 0 ]; then
    from="$releases/download/v${1#v}"
  else
    from="$releases/latest/download"
  fi
  archive="plainship-$arch-unknown-linux-musl.tar.gz"

  if ! command -v docker >/dev/null; then
    echo 'Installing Docker, with the script from https://get.docker.com'
    curl --proto '=https' -fsSL https://get.docker.com | sh
  fi
  if [ ! -e /usr/local/bin/plainship ]; then
    warn_about_port 80
    warn_about_port 443
  fi

  work="$(mktemp -d)"
  trap 'rm -rf "${work:?}"' EXIT
  cd "$work"
  echo 'Downloading Plainship'
  curl --proto-redir '=https' -fsSLO "$from/$archive"
  curl --proto-redir '=https' -fsSLO "$from/SHA256SUMS"
  grep " $archive\$" SHA256SUMS | sha256sum --check --quiet - || fail 'The download is damaged. Try again.'
  tar -xzf "$archive"
  ./plainship install
}

main "$@"
