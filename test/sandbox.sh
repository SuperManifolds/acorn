#!/bin/bash
# runs a test against a real Phoenix client with acorn preloaded, signed into two accounts on the fake Discord in mock/.
# the sandbox has no network, its display is a headless gamescope, and it sees neither the real home folder nor the
# session bus and keyring
#
#   PHOENIX=<folder of a Phoenix build> LOADER=<libacorn.so> test/sandbox.sh [test file, or a command]
#
# LIMIT is how many seconds it may take, or 0 for no limit. with X11=1 the client uses X11 instead of Wayland, and with
# WINDOW=1 it shows up as a window on your desktop. ALSO=<library> preloads another mod's library after libacorn.so, or
# before it with ALSO_FIRST=1
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
if [ "$(uname -s)" = Darwin ]; then
	: "${LOADER:=$here/target/release/libacorn.dylib}"
	export LOADER
	exec bash "$here/test/sandbox-macos.sh" "$@"
fi
: "${PHOENIX:?folder of the Phoenix build}" "${LOADER:=$here/target/release/libacorn.so}"
node=$(dirname "$(dirname "$(readlink -f "$(command -v node)")")")
work=$(mktemp -d "${TMPDIR:-/tmp}/acorn-test.XXXXXX")
echo "work folder: $work"
mkdir -p "$work"/{home,tls,run}; chmod 700 "$work/run"

names=$(node "$here/mock/src/hosts.ts")
cd "$work/tls"
openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem -days 2 -subj "/CN=acorn test" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -keyout key.pem -out request.pem -subj "/CN=discord.com" 2>/dev/null
echo "subjectAltName=DNS:${names// /,DNS:}" > names
openssl x509 -req -in request.pem -CA ca.pem -CAkey ca.key -CAcreateserial -out cert.pem -days 2 -extfile names 2>/dev/null
echo "127.0.0.1 localhost $names" > hosts

gpu=(); for dev in /dev/dri /dev/nvidia*; do if [ -e "$dev" ]; then gpu+=(--dev-bind "$dev" "$dev"); fi; done
also=(); if [ -n "${ALSO:-}" ]; then also=(--ro-bind "$ALSO" /also.so --setenv ALSO_FIRST "${ALSO_FIRST:-}"); fi
window=(); if [ -n "${WINDOW:-}" ]; then
	window=(--ro-bind "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" /desktop --setenv DESKTOP /desktop)
fi
# the private network has only loopback, where the fake Discord may take port 443
exec timeout --foreground "${LIMIT:-180}" unshare --user --map-root-user --net sh -c \
	'ip link set lo up && echo 0 > /proc/sys/net/ipv4/ip_unprivileged_port_start && exec "$@"' sh \
	bwrap --unshare-all --share-net --uid 1000 --gid 1000 --die-with-parent --new-session --clearenv \
	--ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 --symlink usr/bin /sbin \
	--ro-bind /etc /etc --ro-bind "$work/tls/hosts" /etc/hosts --ro-bind /sys /sys --proc /proc --dev /dev "${gpu[@]}" \
	--tmpfs /tmp --bind "$work/home" /home/alice --bind "$work/run" /run/alice --ro-bind "$work/tls" /tls \
	--ro-bind "$node" /node --ro-bind "$PHOENIX" /phoenix --ro-bind "$LOADER" /libacorn.so --ro-bind "$here" /acorn \
	"${window[@]}" "${also[@]}" --setenv HOME /home/alice --setenv PATH /node/bin:/usr/bin --setenv XDG_RUNTIME_DIR /run/alice \
	--setenv LANG C.UTF-8 --setenv SSL_CERT_FILE /tls/ca.pem --setenv NODE_EXTRA_CA_CERTS /tls/ca.pem \
	--setenv LIBDISCORD_DATA_DIR /home/alice/discord --setenv ACORN_HOME /home/alice/acorn \
	--setenv X11 "${X11:-}" --setenv TEST "${1:-e2e.ts}" \
	--chdir /home/alice dbus-run-session -- bash /acorn/test/inside.sh
