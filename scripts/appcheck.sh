#!/bin/sh
# Drive the real Mac app in a sandbox and take screenshots of it, for checking a change by
# eye (see VALIDATION.md). Never touches ~/.harness or a real AI CLI: everything runs from
# target/appcheck with the fake agent standing in for Claude Code / Codex / Gemini /
# OpenCode, and /bin/sh for terminals.
#
#   scripts/appcheck.sh start        build (release, with the `automation` feature), start a
#                                    sandboxed daemon and open the app
#   scripts/appcheck.sh env          print the exports for running `harness` in the sandbox
#                                    (`gh` is the fake one: PRs from $FAKEGH_DIR/search.json)
#                                    (eval "$(scripts/appcheck.sh env)"; harness new claude …)
#   scripts/appcheck.sh js  < file   run JavaScript in the page (wrapped in { } for you)
#   scripts/appcheck.sh shot NAME    save a screenshot to target/appcheck/shots/NAME.png
#   scripts/appcheck.sh size WxH     resize the window (e.g. 1000x640)
#   scripts/appcheck.sh stop         quit the app and stop the sandboxed daemon
#
# In the page, `model` is the last model from Rust, `invoke(...)` calls Rust commands, and
# `term` is the xterm.js terminal. To log from a script, put text where a screenshot shows
# it (e.g. `setBanner('…')`).
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd)
BOX=$ROOT/target/appcheck
AUTO=$BOX/auto
HOME_DIR=$BOX/home
APP=$BOX/harness.app
REL=$ROOT/target/release

sandbox_env() {
  echo "export HARNESS_HOME='$HOME_DIR'"
  for tool in CLAUDE CODEX GEMINI OPENCODE; do
    echo "export HARNESS_${tool}_BIN='$REL/fakeagent'"
  done
  echo "export HARNESS_SHELL_BIN=/bin/sh"
  # Where the fake agent saves conversations as Claude Code; never the real ~/.claude.
  echo "export CLAUDE_CONFIG_DIR='$HOME_DIR/claude'"
  echo "export HARNESS_NOTIFY_LOG='$HOME_DIR/notifications.log'"
  # PR reviews (M12): a fake `gh` fed from files in the sandbox; never GitHub. A wrapper,
  # because the daemon runs `gh` with the app's (login shell's) environment.
  echo "export HARNESS_GH_BIN='$BOX/gh'"
  echo "export FAKEGH_DIR='$HOME_DIR/fakegh'"
  echo "export PATH='$REL':\"\$PATH\""
}

case "${1:-}" in
start)
  cargo build --release -p harness -p fakeagent
  cargo build --release -p harness-app --features automation
  [ -d "$REL/bundle/harness.app" ] || scripts/build-app.sh
  rm -rf "$APP" "$AUTO"
  mkdir -p "$BOX/shots" "$AUTO" "$HOME_DIR" "$HOME_DIR/fakegh"
  printf '#!/bin/sh\nFAKEGH_DIR=%s exec %s "$@"\n' "'$HOME_DIR/fakegh'" "'$REL/fakegh'" > "$BOX/gh"
  chmod +x "$BOX/gh"
  cp -R "$REL/bundle/harness.app" "$APP"
  cp "$REL/harness-app" "$APP/Contents/MacOS/harness-app"
  cp "$REL/harness" "$APP/Contents/MacOS/harness"
  eval "$(sandbox_env)"
  # Start the daemon from here, so it (and the agents) get the sandbox's settings.
  harness ls >/dev/null
  HARNESS_APP="$APP" HARNESS_APP_AUTOMATION="$AUTO" harness app
  echo "app started; sandbox home: $HOME_DIR"
  ;;
env)
  sandbox_env
  ;;
js)
  # Written under another name, then renamed: the app must never read half a file.
  tmp=$BOX/.next.tmp
  { echo "{"; cat; echo "}"; } > "$tmp"
  # Numbered, so scripts run in the order they were sent.
  n=$(cat "$BOX/.seq" 2>/dev/null || echo 0)
  n=$((n + 1))
  echo "$n" > "$BOX/.seq"
  mv "$tmp" "$AUTO/$(printf %08d "$n").js"
  ;;
size)
  wh=${2:?usage: appcheck.sh size WIDTHxHEIGHT}
  echo "$wh" > "$BOX/.size.tmp" && mv "$BOX/.size.tmp" "$AUTO/window.size"
  sleep 0.5
  ;;
shot)
  name=${2:?usage: appcheck.sh shot NAME}
  rm -f "$AUTO/$name.tiff"
  : > "$AUTO/.$name.tmp" && mv "$AUTO/.$name.tmp" "$AUTO/$name.shot"
  i=0
  while [ ! -s "$AUTO/$name.tiff" ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i + 1)); done
  sleep 0.3 # let the file be written completely
  [ -s "$AUTO/$name.tiff" ] || { echo "no screenshot (is the app running?)" >&2; exit 1; }
  sips -s format png "$AUTO/$name.tiff" --out "$BOX/shots/$name.png" >/dev/null
  rm -f "$AUTO/$name.tiff"
  echo "$BOX/shots/$name.png"
  ;;
stop)
  pkill -f "$APP/Contents/MacOS/harness-app" 2>/dev/null || true
  eval "$(sandbox_env)"
  harness daemon --stop || true
  ;;
*)
  sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
  ;;
esac
