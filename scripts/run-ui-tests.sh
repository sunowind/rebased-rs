#!/usr/bin/env bash
# Runs the declarative UI regression scenarios of tests/ui/*.toml against the running desktop app.
#
# The scenarios drive the real WKWebView through `tauri-pilot` (JSON-RPC over the plugin's Unix
# socket). See tests/ui/README.md for the coverage of each scenario and the selector conventions.
#
# Prerequisites:
#   1. a debug build of the app is running (tauri_plugin_pilot is debug-only), ideally opened on the
#      fixture repository so the first scenario step does not have to wait for a fresh checkout:
#          pnpm tauri dev -- -- /tmp/rebased-ui-fixture
#   2. `tauri-pilot` is installed:  cargo install tauri-pilot-cli
#   3. the UI language is English (Settings → Appearance → Language): the scenarios assert the
#      English menu / tooltip labels (aria-label, data-tip) of the IntelliJ texts.
#
# Usage:
#   bash scripts/run-ui-tests.sh                     # every tests/ui/*.toml
#   bash scripts/run-ui-tests.sh 01 05               # only the scenarios whose file name matches
#   UI_TEST_KEEP_FIXTURE=1 bash scripts/run-ui-tests.sh
#   FIXTURE_DIR=/tmp/rebased-ui-fixture bash scripts/run-ui-tests.sh
#
# Exit code: 0 = every scenario passed, 1 = at least one failed, 2 = the environment is not ready
# (no tauri-pilot binary, no app answering on the socket, missing scenario files).
#
# The fixture repository is recreated before every scenario (tests/ui/*.toml hard-code
# /tmp/rebased-ui-fixture); every scenario therefore starts from the same deterministic Git state.
set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCENARIO_DIR="$REPO_ROOT/tests/ui"
FIXTURE_SCRIPT="$REPO_ROOT/scripts/create-ui-fixture-repo.sh"
FIXTURE_DIR="${FIXTURE_DIR:-/tmp/rebased-ui-fixture}"
SCREENSHOT_DIR="${UI_TEST_SCREENSHOTS:-/tmp/rebased-ui-failures}"

# ---- output helpers ---------------------------------------------------------------------------
if [ -t 1 ]; then
	BOLD="$(printf '\033[1m')"
	DIM="$(printf '\033[2m')"
	GREEN="$(printf '\033[32m')"
	RED="$(printf '\033[31m')"
	RESET="$(printf '\033[0m')"
else
	BOLD="" DIM="" GREEN="" RED="" RESET=""
fi

say() { printf '%s\n' "$*"; }
section() { printf '\n%s== %s ==%s\n' "$BOLD" "$*" "$RESET"; }
note() { printf '%s%s%s\n' "$DIM" "$*" "$RESET"; }
die() {
	printf '%serror:%s %s\n' "$RED" "$RESET" "$*" >&2
	exit 2
}

# ---- locate tauri-pilot -----------------------------------------------------------------------
# Never auto-discover and drive a developer's running app. The caller must
# launch a separate instance and select its dedicated pilot socket explicitly.
[ "${UI_TEST_ISOLATED:-0}" = "1" ] && [ -n "${TAURI_PILOT_SOCKET:-}" ] || die "use a separately launched app instance and set UI_TEST_ISOLATED=1 and its TAURI_PILOT_SOCKET"

resolve_pilot() {
	if [ -n "${TAURI_PILOT:-}" ]; then
		[ -x "${TAURI_PILOT}" ] && { printf '%s' "$TAURI_PILOT"; return 0; }
		return 1
	fi
	if command -v tauri-pilot >/dev/null 2>&1; then
		command -v tauri-pilot
		return 0
	fi
	if [ -x "$HOME/.cargo/bin/tauri-pilot" ]; then
		printf '%s' "$HOME/.cargo/bin/tauri-pilot"
		return 0
	fi
	return 1
}

PILOT="$(resolve_pilot)" || die "tauri-pilot not found — install it with 'cargo install tauri-pilot-cli' or set TAURI_PILOT=/path/to/tauri-pilot"

[ -d "$SCENARIO_DIR" ] || die "no scenario directory at $SCENARIO_DIR"
[ -x "$FIXTURE_SCRIPT" ] || [ -f "$FIXTURE_SCRIPT" ] || die "missing $FIXTURE_SCRIPT"

# ---- environment checks -----------------------------------------------------------------------
section "environment"
say "tauri-pilot : $PILOT ($("$PILOT" --version 2>/dev/null | head -1))"
say "fixture     : $FIXTURE_DIR"
say "screenshots : $SCREENSHOT_DIR"
mkdir -p "$SCREENSHOT_DIR" || die "cannot create $SCREENSHOT_DIR"

if ! "$PILOT" ping >/dev/null 2>&1; then
	printf '%s' "$RED"
	cat <<'EOF'
error: the app is not answering on the tauri-pilot socket.

Start the desktop app in a debug build (the pilot plugin is compiled out of release builds):
    pnpm tauri dev -- -- /tmp/rebased-ui-fixture

and keep it running in another terminal. `tauri-pilot ping` must answer before the suite starts.
EOF
	printf '%s' "$RESET"
	exit 2
fi
say "connectivity: ok"

if ! "$PILOT" windows >/dev/null 2>&1; then
	die "tauri-pilot answers but lists no window — is the workbench window still loading?"
fi

# ---- scenario selection -----------------------------------------------------------------------
scenarios=()
selected_already() { # <file>
	local existing
	for existing in ${scenarios[@]+"${scenarios[@]}"}; do
		[ "$existing" = "$1" ] && return 0
	done
	return 1
}
if [ "$#" -gt 0 ]; then
	for pattern in "$@"; do
		matched=0
		for file in "$SCENARIO_DIR"/*.toml; do
			case "$(basename "$file")" in
				*"$pattern"*)
					matched=1
					selected_already "$file" || scenarios+=("$file")
					;;
			esac
		done
		[ "$matched" = "1" ] || die "no scenario file in $SCENARIO_DIR matches '$pattern'"
	done
else
	for file in "$SCENARIO_DIR"/*.toml; do
		scenarios+=("$file")
	done
fi
[ "${#scenarios[@]}" -gt 0 ] || die "no tests/ui/*.toml scenario found"

# ---- fixture ----------------------------------------------------------------------------------
reset_fixture() {
	if [ "${UI_TEST_KEEP_FIXTURE:-0}" = "1" ]; then
		note "  fixture kept (UI_TEST_KEEP_FIXTURE=1)"
		return 0
	fi
	bash "$FIXTURE_SCRIPT" "$FIXTURE_DIR" >/dev/null
}

# ---- secondary windows ------------------------------------------------------------------------
# The standalone diff / merge windows are separate webviews, and a scenario step cannot target
# another window (only `tauri-pilot run --window <label>` can). The runner therefore checks them
# right after the scenario that opens them, while they are still on screen.
window_labels() {
	"$PILOT" windows --json | node -e '
let raw = "";
process.stdin.on("data", chunk => { raw += chunk; });
process.stdin.on("end", () => {
  try {
    const windows = JSON.parse(raw).windows;
    if (!Array.isArray(windows) || windows.some(w => typeof w.label !== "string")) throw Error("invalid window list");
    const list = windows.map(w => w.label);
    process.stdout.write(list.join("\n"));
  } catch (err) {
    process.stderr.write("cannot parse window list\n");
    process.exitCode = 1;
  }
});
'
}

new_window_with_prefix() { # <prefix> <labels before scenario>
	local prefix="$1" before="$2" labels label attempt
	for attempt in {1..20}; do
		labels="$(window_labels)" || return 1
		while IFS= read -r label; do
			case "$label" in "$prefix"*)
				if ! printf '%s\n' "$before" | grep -Fxq -- "$label"; then
					printf '%s\n' "$label"
					return 0
				fi ;;
			esac
		done <<< "$labels"
		sleep 0.25
	done
	return 1
}

aux_pass=0
aux_fail=0
aux_checks() { # <scenario file base name>
	local label ok out
	case "$1" in
		04-*)
			label="$(new_window_with_prefix 'diff-' "$windows_before")" || { say "  FAIL no new diff window or window enumeration failed"; aux_fail=$((aux_fail + 1)); return; }
			say "  secondary window: $label"
			ok=1
			"$PILOT" --window "$label" wait --selector ".diff-toolbar" --timeout 5000 >/dev/null 2>&1 || ok=0
			for target in ".diff-toolbar" ".diff-body.side"; do
				if ! "$PILOT" --window "$label" assert visible "$target" >/dev/null 2>&1; then
					say "  ${RED}FAIL${RESET} $label is missing $target"
					ok=0
				fi
			done
			;;
		05-*)
			label="$(new_window_with_prefix 'merge-' "$windows_before")" || { say "  FAIL no new merge window or window enumeration failed"; aux_fail=$((aux_fail + 1)); return; }
			say "  secondary window: $label"
			ok=1
			"$PILOT" --window "$label" wait --selector ".mg-pane" --timeout 5000 >/dev/null 2>&1 || ok=0
			if ! out="$("$PILOT" --window "$label" assert count ".mg-pane" 3 2>&1)"; then
				say "  ${RED}FAIL${RESET} $label does not render the three merge panes: ${out}"
				ok=0
			fi
			for target in '.mg-pane[data-pane="left"]' '.mg-pane[data-pane="result"]' '.mg-pane[data-pane="right"]'; do
				if ! "$PILOT" --window "$label" assert visible "$target" >/dev/null 2>&1; then
					say "  ${RED}FAIL${RESET} $label is missing $target"
					ok=0
				fi
			done
			;;
		*) return 0 ;;
	esac
	if [ "$ok" = "1" ]; then
		say "  ${GREEN}PASS${RESET} $label rendered"
		aux_pass=$((aux_pass + 1))
	else
		aux_fail=$((aux_fail + 1))
	fi
}

# ---- run --------------------------------------------------------------------------------------
if [ "${UI_TEST_KEEP_FIXTURE:-0}" != "1" ]; then
	section "fixture"
	reset_fixture || die "cannot create the fixture repository in $FIXTURE_DIR"
	say "created $FIXTURE_DIR (recreated before every scenario)"
fi

section "scenarios"
names=()
results=()
durations=()
passed=0
failed=0

for file in "${scenarios[@]}"; do
	name="$(basename "$file")"
	printf '\n%s── %s%s\n' "$BOLD" "$name" "$RESET"
	if [ "${UI_TEST_KEEP_FIXTURE:-0}" != "1" ]; then
		if ! reset_fixture; then
			say "${RED}FAIL${RESET} $name (fixture reset failed)"
			names+=("$name") results+=("FAIL") durations+=("0s") failed=$((failed + 1))
			continue
		fi
	fi
	start=$SECONDS
	windows_before="$(window_labels)" || {
		say "${RED}FAIL${RESET} $name (cannot enumerate existing windows)"
		names+=("$name") results+=("FAIL") durations+=("0s") failed=$((failed + 1))
		continue
	}
	"$PILOT" run "$file" --screenshots-dir "$SCREENSHOT_DIR"
	status=$?
	elapsed=$((SECONDS - start))
	names+=("$name")
	durations+=("${elapsed}s")
	if [ "$status" -eq 0 ]; then
		results+=("PASS")
		passed=$((passed + 1))
	else
		results+=("FAIL")
		failed=$((failed + 1))
	fi
	aux_checks "$name"
done

# ---- summary ----------------------------------------------------------------------------------
section "summary"
i=0
while [ "$i" -lt "${#names[@]}" ]; do
	case "${results[$i]}" in
		PASS) color="$GREEN" ;;
		*) color="$RED" ;;
	esac
	printf '%s%-4s%s %-34s %s%s%s\n' "$color" "${results[$i]}" "$RESET" "${names[$i]}" "$DIM" "${durations[$i]}" "$RESET"
	i=$((i + 1))
done

say ""
say "scenarios: ${passed} passed, ${failed} failed (of ${#names[@]})"
if [ $((aux_pass + aux_fail)) -gt 0 ]; then
	say "secondary windows: ${aux_pass} passed, ${aux_fail} failed"
fi
say "failure screenshots: $SCREENSHOT_DIR"
say "secondary windows left open (diff-/merge-) can be inspected with: $PILOT windows"

if [ "$failed" -gt 0 ] || [ "$aux_fail" -gt 0 ]; then
	printf '\n%sUI regression suite FAILED%s\n' "$RED" "$RESET"
	exit 1
fi
printf '\n%sUI regression suite PASSED%s\n' "$GREEN" "$RESET"
