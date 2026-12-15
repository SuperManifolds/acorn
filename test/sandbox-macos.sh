#!/bin/bash
# macOS half of sandbox.sh: runs a test against an ad-hoc-signed APFS clone of a Phoenix .app bundle with
# libacorn.dylib and a test-only network/TLS/keychain isolation shim
set -eu
: "${PHOENIX:?folder of the Phoenix build (or .app bundle)}" "${LOADER:?libacorn.dylib}"
here=$(cd "$(dirname "$0")/.." && pwd)
# keep path short so Unix sockets stay well under macOS's 104-byte sun_path limit
work=$(mktemp -d /tmp/acorn-test.XXXXXX)
echo "work folder: $work"

phoenix_pid=
mock_pid=
cleanup() {
	[ -n "$phoenix_pid" ] && kill -TERM "$phoenix_pid" 2>/dev/null || true
	[ -n "$mock_pid" ] && kill -TERM "$mock_pid" 2>/dev/null || true
	sleep 0.3
	[ -n "$phoenix_pid" ] && kill -KILL "$phoenix_pid" 2>/dev/null || true
	[ -n "$mock_pid" ] && kill -KILL "$mock_pid" 2>/dev/null || true
	wait 2>/dev/null || true
}
trap cleanup EXIT

mkdir -p "$work"/{home/discord,home/acorn,tls,run,app}
chmod 700 "$work/run"

# locate the .app bundle from either a phoenix-<version> directory or a direct .app path
if [[ "$PHOENIX" == *.app ]]; then
	src_app=$PHOENIX
else
	src_app=$(find "$PHOENIX" -maxdepth 1 -name '*.app' -type d | head -n 1)
fi
if [ -z "${src_app:-}" ] || [ ! -d "$src_app" ]; then
	echo "no .app bundle found in $PHOENIX" >&2
	exit 1
fi
app_name=$(basename "$src_app")
exe_name=$(/usr/bin/plutil -extract CFBundleExecutable raw "$src_app/Contents/Info.plist")

# clone+sign the app bundle, compile+sign the shim, and generate the ephemeral CA/server certs in parallel
app_copy="$work/app/$app_name"
shim="$work/sandbox-shim.dylib"
names=$(node "$here/mock/src/hosts.ts")
arch=$(/usr/bin/file -b "$src_app/Contents/MacOS/$exe_name" | grep -q arm64 && echo arm64 || echo x86_64)

(
	if ! /bin/cp -cR "$src_app" "$app_copy" 2>/dev/null; then
		rm -rf "$app_copy"
		/usr/bin/ditto "$src_app" "$app_copy"
	fi
	/usr/bin/xattr -cr "$app_copy"
	if [ -z "${WINDOW:-}" ]; then
		/usr/bin/plutil -replace LSUIElement -bool true "$app_copy/Contents/Info.plist"
	fi
	/usr/bin/codesign --force --sign - "$app_copy" >/dev/null 2>&1
) &
clone_pid=$!

(
	/usr/bin/clang -dynamiclib -O2 -fblocks -arch "$arch" -lobjc \
		-framework AppKit -framework CoreFoundation -framework Security -framework UserNotifications \
		"$here/test/macos-shim.c" -o "$shim"
	/usr/bin/codesign --force --sign - "$shim" >/dev/null 2>&1
) &
shim_pid=$!

(
	cd "$work/tls"
	openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem -days 2 \
		-subj "/CN=acorn test" \
		-addext "basicConstraints=critical,CA:TRUE" \
		-addext "keyUsage=critical,keyCertSign,cRLSign" 2>/dev/null
	openssl x509 -in ca.pem -outform der -out ca.der 2>/dev/null
	openssl req -newkey rsa:2048 -nodes -keyout key.pem -out request.pem -subj "/CN=discord.com" 2>/dev/null
	cat > names << EOF
subjectAltName=DNS:${names// /,DNS:}
extendedKeyUsage=serverAuth
keyUsage=digitalSignature,keyEncipherment
EOF
	openssl x509 -req -in request.pem -CA ca.pem -CAkey ca.key -CAcreateserial -out cert.pem -days 2 -extfile names 2>/dev/null
) &
tls_pid=$!

wait "$clone_pid" && wait "$shim_pid" && wait "$tls_pid"

# pick two unused loopback ports for the mock server
read -r ctrl_port tls_port <<< "$(node -e '
	const net = require("node:net");
	const free = () => new Promise((resolve) => {
		const s = net.createServer();
		s.listen(0, "127.0.0.1", () => { const p = s.address().port; s.close(() => resolve(p)); });
	});
	Promise.all([free(), free()]).then(([a, b]) => console.log(a, b));
')"

# wrap acorn so test scripts invoking $ACORN_BIN automatically inherit the sandbox network/TLS shim
acorn_wrap="$work/acorn"
cat > "$acorn_wrap" << EOF
#!/bin/sh
exec env DYLD_INSERT_LIBRARIES="$shim" "$here/target/release/acorn" "\$@"
EOF
chmod +x "$acorn_wrap"

export DATA="$work/home/discord"
export CLIENT_LOG="$work/home/discord.log"
export XDG_RUNTIME_DIR="$work/run"
export ACORN_HOME="$work/home/acorn"
export ACORN_BIN="$acorn_wrap"
export MOCK_URL="http://127.0.0.1:$ctrl_port"
export ACORN_SANDBOX_HOSTS="$names"
export ACORN_SANDBOX_TLS_PORT="$tls_port"
export ACORN_SANDBOX_CA_DER="$work/tls/ca.der"

node "$here/mock/src/main.ts" --tls "$work/tls" --tls-port "$tls_port" --port "$ctrl_port" \
	--log "$work/home/traffic.ndjson" > "$work/mock.log" 2>&1 &
mock_pid=$!
disown "$mock_pid" 2>/dev/null || true
for _ in $(seq 1 50); do
	curl -sf "$MOCK_URL/accounts" >/dev/null && break
	sleep 0.1
done

# sign both accounts in using macOS Phoenix's keychain bundle schema
curl -s "$MOCK_URL/accounts" | node -e '
	const fs = require("node:fs");
	const [dataDir, secretsFile] = process.argv.slice(1);
	const accs = JSON.parse(fs.readFileSync(0, "utf8")).filter((a) => ["me", "alt"].includes(a.label));
	const accounts = accs.map((a) => ({
		id: a.id,
		username: a.label,
		discriminator: null,
		global_name: null,
		avatar: null,
	}));
	const entries = {};
	for (const a of accs) entries[`multi:${a.id}`] = { token: a.token };
	fs.writeFileSync(`${dataDir}/accounts.json`, JSON.stringify(accounts));
	fs.writeFileSync(secretsFile, `libdiscord:secrets\t${JSON.stringify({ v: 1, entries })}\n`);
	fs.writeFileSync(`${dataDir}/device_prefs.json`, JSON.stringify({ "desktop.main_account": accs[0].id }));
	fs.writeFileSync(`${dataDir}/session.json`, JSON.stringify({ user_id: accs[0].id, server_time_ms: Date.now() }));
' "$DATA" "$work/home/secrets.tsv"

preload="$shim:$LOADER"
if [ -n "${ALSO:-}" ]; then
	if [ -n "${ALSO_FIRST:-}" ]; then
		preload="$shim:$ALSO:$LOADER"
	else
		preload="$shim:$LOADER:$ALSO"
	fi
fi

headless=1
[ -n "${WINDOW:-}" ] && headless=0

env -i \
	HOME="$work/home" \
	USER="${USER:-$(id -un)}" \
	PATH="/usr/bin:/bin" \
	DISCORD_DESKTOP_MALLOC_REEXEC=1 \
	MallocNanoZone=0 \
	MallocSpaceEfficient=1 \
	MallocAggressiveMadvise=1 \
	MallocMaxMagazines=1 \
	LIBDISCORD_DATA_DIR="$DATA" \
	XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
	ACORN_HOME="$ACORN_HOME" \
	SSL_CERT_FILE="$work/tls/ca.pem" \
	ACORN_SANDBOX_HOSTS="$names" \
	ACORN_SANDBOX_TLS_PORT="$tls_port" \
	ACORN_SANDBOX_CA_DER="$work/tls/ca.der" \
	ACORN_SANDBOX_SECRETS="$work/home/secrets.tsv" \
	ACORN_SANDBOX_HEADLESS="$headless" \
	DYLD_INSERT_LIBRARIES="$preload" \
	"$app_copy/Contents/MacOS/$exe_name" > "$CLIENT_LOG" 2>&1 &
phoenix_pid=$!
disown "$phoenix_pid" 2>/dev/null || true

test_cmd=${1:-e2e.ts}
status=0
case $test_cmd in
*' '*) bash -c "$test_cmd" || status=$? ;;
*) node "$here/test/$test_cmd" || status=$? ;;
esac
if [ "$status" -ne 0 ]; then
	grep acorn "$CLIENT_LOG" | tail -n 40 || true
	exit "$status"
fi
