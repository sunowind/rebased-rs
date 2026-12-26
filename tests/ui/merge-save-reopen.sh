#!/bin/bash
# Run only on a newly prepared, English, isolated macOS debug Rebased instance.
# The wrapper must independently verify PID/socket/app-data ownership before every command.
set -euo pipefail
pilot=${1:?Usage: bash tests/ui/merge-save-reopen.sh VERIFIED_PILOT_WRAPPER TEMP_DIRECTORY}
scratch=${2:?Missing temporary fixture parent directory}
[[ "$pilot" == /* && -x "$pilot" && -d "$scratch" ]] || exit 64
scratch="$(cd "$scratch" && pwd -P)"
[[ "$scratch" == /private/tmp/* || "$scratch" == /tmp/* ]] || { echo "Fixture parent must be under /tmp" >&2; exit 64; }
fail() { printf '%s\n' "$*" >&2; exit 1; }
# The wrapper is provided by the isolated launcher; do not use auto-discovery.
"$pilot" ping >/dev/null
window=main
js() { "$pilot" --window "$window" eval - <<<"$1"; }
wait_js() {
  js "(async()=>{for(let i=0;i<60;i++){if($1)return true;await new Promise(r=>setTimeout(r,100));}throw new Error('$2');})()"
}
click_named() {
  js "(()=>{const btn=[...document.querySelectorAll('$1')].find(el=>'$2'.split('|').includes(el.textContent.trim()));if(!btn||btn.disabled||!btn.getClientRects().length)throw new Error('Missing visible $2');setTimeout(()=>btn.click(),0);return true;})()"
}
js "(async()=>{const s=await window.__TAURI_INTERNALS__.invoke('app_get_state');if(s.repos.length)throw new Error('Start with a fresh empty isolated profile');return true;})()"
root="$(mktemp -d "$scratch/merge-save-reopen.XXXXXX")"
[[ "$root" =~ ^[a-zA-Z0-9_./-]+$ ]] || fail "Fixture path is not safe for JS interpolation"
gitf() {
  env -i PATH=/usr/bin:/bin GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 \
    /usr/bin/git -C "$root" -c core.hooksPath=/dev/null \
    -c user.name='Merge fixture' -c user.email=merge-fixture@example.invalid -c commit.gpgsign=false "$@"
}
gitf init -q -b main
printf 'header\nbase-value\nfooter' > "$root/conflict.txt"
printf 'unrelated invariant\n' > "$root/unrelated.txt"
gitf add -- conflict.txt unrelated.txt
gitf commit -qm base
gitf switch -qc feature
printf 'header\nfeature-value\nfooter' > "$root/conflict.txt"
gitf commit -qam feature
gitf switch -q main
printf 'header\nmain-value\nfooter' > "$root/conflict.txt"
gitf commit -qam main
if gitf merge --no-edit feature; then fail 'Expected fixture text conflict'; fi
head="$(gitf rev-parse HEAD)"
merge_head="$(gitf rev-parse MERGE_HEAD)"
index="$(gitf ls-files -s)"
[[ "$(gitf ls-files -u -- conflict.txt | wc -l | tr -d ' ')" == 3 ]] || fail 'Expected exactly three conflict stages'
# The Git fixture is independent from Tauri state. Keep oracle files outside the repository.
oracle="$(mktemp -d "$scratch/merge-oracle.XXXXXX")"
cp "$root/unrelated.txt" "$oracle/unrelated"
marker='unapplied-merge-draft-sentinel'
mode=${3:-gutter-and-type}
case "$mode" in
  gutter-and-type) chosen=main-value ;;
  typed-only) chosen=base-value ;;
  *) fail "Unknown edit mode: $mode (expected gutter-and-type or typed-only)" ;;
esac
printf '%s-header\n%s\nfooter' "$marker" "$chosen" > "$oracle/expected"
assert_index() {
  [[ "$(gitf rev-parse HEAD)" == "$head" && "$(gitf rev-parse MERGE_HEAD)" == "$merge_head" ]] || fail 'HEAD/MERGE_HEAD changed during draft'
  [[ "$(gitf ls-files -s)" == "$index" ]] || fail 'Draft unexpectedly changed index stages'
  cmp "$root/unrelated.txt" "$oracle/unrelated"
}
windows() { "$pilot" windows --json; }
merge_window() {
  windows | python3 -c 'import json,sys; raw=json.load(sys.stdin); raw=raw.get("windows",[]) if isinstance(raw,dict) else raw; print("\n".join(r["label"] for r in raw if r["label"].startswith("merge-")))'
}
wait_window() {
  local label i
  for ((i=0;i<40;i++)); do
    label="$(merge_window)" || fail 'Cannot enumerate app windows'
    if [[ -n "$label" && "$label" != *$'\n'* ]]; then printf '%s\n' "$label"; return; fi
    sleep .2
  done
  fail 'Expected exactly one new 3-way Merge window'
}
wait_closed() {
  local label i
  for ((i=0;i<40;i++)); do
    label="$(merge_window)" || fail 'Cannot enumerate app windows'
    if [[ -z "$label" ]]; then return; fi
    sleep .2
  done
  fail "Merge window stayed open: $window"
}
initial_windows="$(merge_window)" || fail 'Cannot enumerate app windows'
[[ -z "$initial_windows" ]] || fail 'A merge window is already open'
js "(async()=>{const api=window.__TAURI_INTERNALS__;await api.invoke('app_open_repo',{params:{path:'$root'}});await api.invoke('app_set_active_repo',{params:{root:'$root'}});const s=await api.invoke('app_get_state');if(s.repos.length!==1||s.repos[0].root!=='$root')throw new Error('Wrong disposable repo');return s.repos[0].root;})()"
wait_js "!!document.querySelector('.tab-view.active .log-table')" 'Fixture log did not render'
js "(()=>{const stripe=document.querySelector('.side-stripe-button[aria-label=Commit]');if(stripe)stripe.click();const side=document.querySelector('.side-head .side-switch[aria-label=Commit]');if(side)side.click();return true;})()"
wait_js "!!document.querySelector('.commit-sidebar .operation-banner .ui-link')" 'Expected a merge operation banner'
click_named '.commit-sidebar .operation-banner .ui-link' 'Resolve…'
wait_js "document.querySelector('.dialog-root[aria-label=Conflicts]')?.textContent.includes('conflict.txt')" 'Wrong Conflicts row'
open_editor() {
  window=main
  click_named '.dialog-root[aria-label=Conflicts] .dialog-south button' 'Resolve Manually'
  window="$(wait_window)"
  wait_js "document.querySelectorAll('.mg-pane').length===3 && !!document.querySelector('.mg-result .cm-content')" 'Missing three-way panes'
}
editor_text() {
  printf "%s" "[...document.querySelectorAll('.mg-result .cm-content > .cm-line')].map(x=>x.textContent).join('\\n')"
}
open_editor
# Use the browser editing surface, not a direct merge IPC or app-internal state injection.
wait_js "$(editor_text) === 'header\\nbase-value\\nfooter'" 'Unexpected initial Result text'
if [[ "$mode" == gutter-and-type ]]; then
  # Apply just the left gutter action, then edit the Result through the WebView.
  js "(()=>{const button=document.querySelector('.mg-left .mg-op[data-action=apply]');if(!button)throw new Error('Missing left gutter Accept');button.click();return true;})()"
  wait_js "$(editor_text) === 'header\\nmain-value\\nfooter'" 'Left gutter did not apply exact fixture side'
fi
js "(()=>{const editor=document.querySelector('.mg-result .cm-content');const first=editor.querySelector('.cm-line');editor.focus();const s=getSelection();s.setBaseAndExtent(first.firstChild,0,first.firstChild,0);if(!document.execCommand('insertText',false,'$marker-'))throw new Error('Result editor rejected insertion');return true;})()"
wait_js "$(editor_text) === '$marker-header\\n$chosen\\nfooter'" 'Result did not receive exact edited text'
click_named '.mg-south button' 'Save and Close|保存并关闭'
wait_js "!!document.querySelector('.mg-ask')" 'Dirty close must ask confirmation'
click_named '.mg-ask button' 'Continue Merge|继续合并'
wait_js "!document.querySelector('.mg-ask') && $(editor_text) === '$marker-header\\n$chosen\\nfooter'" 'Continue Merge did not preserve Result'
assert_index
# A draft checkpoint is allowed to update the worktree before confirmation. It must not stage.
click_named '.mg-south button' 'Save and Close|保存并关闭'
wait_js "!!document.querySelector('.mg-ask')" 'Dirty close confirmation missing'
click_named '.mg-ask button' 'Save and Close|保存并关闭'
wait_closed
cmp "$root/conflict.txt" "$oracle/expected"
assert_index
printf 'PASS (%s): dirty Continue Merge preserves the open draft; Save and Close persists exact bytes and leaves HEAD, MERGE_HEAD, all index stages and unrelated file unchanged.\n' "$mode"
open_editor
wait_js "$(editor_text) === '$marker-header\\n$chosen\\nfooter'" 'Same-session reopen did not load the exact saved Result'
cmp "$root/conflict.txt" "$oracle/expected"
assert_index
click_named '.mg-south button' 'Save and Close|保存并关闭'
wait_js "!!document.querySelector('.mg-ask')" 'Reopened draft close confirmation missing'
click_named '.mg-ask button' 'Save and Close|保存并关闭'
wait_closed
# Close only the intended Conflicts dialog; no Git continuation.
window=main
click_named '.dialog-root[aria-label=Conflicts] .dialog-south button' Close
wait_js "!document.querySelector('.dialog-root[aria-label=Conflicts]')" 'Conflicts dialog did not close'
assert_index
printf 'PASS: reopening the same conflict in its existing Conflicts session shows the saved Result; Git remains unresolved. Fixture: %s\n' "$root"

# Closing the whole dialog disposed of the old session. Reopen the file via
# a newly created Conflicts dialog, not just another child of the same dialog.
click_named '.commit-sidebar .operation-banner .ui-link' 'Resolve…'
wait_js "document.querySelector('.dialog-root[aria-label=Conflicts]')?.textContent.includes('conflict.txt')" 'Fresh Conflicts dialog lacks fixture'
open_editor
cmp "$root/conflict.txt" "$oracle/expected"
assert_index
wait_js "$(editor_text) === '$marker-header\\n$chosen\\nfooter'" 'Fresh conflict session did not restore the exact saved draft'
click_named '.mg-south button' 'Save and Close|保存并关闭'
wait_js "!!document.querySelector('.mg-ask')" 'Fresh draft close confirmation missing'
click_named '.mg-ask button' 'Save and Close|保存并关闭'
wait_closed
window=main
click_named '.dialog-root[aria-label=Conflicts] .dialog-south button' Close
wait_js "!document.querySelector('.dialog-root[aria-label=Conflicts]')" 'Fresh Conflicts dialog did not close'
cmp "$root/conflict.txt" "$oracle/expected"
assert_index
printf 'PASS: a fresh Conflicts session restores the exact saved draft and still leaves Git unresolved.\n'
