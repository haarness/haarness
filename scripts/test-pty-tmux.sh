#!/bin/sh
set -eu

session="haarness-pty-e2e-$$"
test_root="$(mktemp -d)"
token="haarness-pty-e2e-token"
cleanup() {
  tmux kill-session -t "$session" 2>/dev/null || true
  rm -rf "$test_root"
}
trap cleanup EXIT INT TERM

if [ -n "${HAARNESS_BIN:-}" ]; then
  binary="$HAARNESS_BIN"
else
  cargo build -q -p haarness-cli
  binary="$PWD/target/debug/haarness"
fi
case "$binary" in
  /*) ;;
  *) binary="$PWD/${binary#./}" ;;
esac
[ -x "$binary" ] || { echo "Haarness binary is not executable: $binary" >&2; exit 1; }
mkdir -p "$test_root/workspace" "$test_root/home"
# The commands run in the tmux server's environment, not this shell's, when a
# tmux server is already running: say what they need. The echo provider keeps
# the TUI on its chat instead of the first-run "Welcome to Haarness" picker,
# which would take the keys typed below.
run_env="env HAARNESS_TEST_PROVIDER=1 HAARNESS_HOME='$test_root/home'"
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
base="http://127.0.0.1:$port"

tmux new-session -d -s "$session" -x 100 -y 30 \
  "$run_env '$binary' --data-dir '$test_root/data' --workspace '$test_root/workspace' --trust-project serve --host 127.0.0.1 --port '$port' --token '$token'"

# Waits for the TUI pane to show text matching $1 (a basic regex); else
# prints the pane and $2 and fails.
wait_for() {
  for _ in $(seq 1 400); do
    pane="$(tmux capture-pane -p -t "$session":tui.0)"
    if echo "$pane" | grep -q "$1"; then
      return 0
    fi
    sleep 0.05
  done
  echo "$pane" >&2
  echo "$2" >&2
  exit 1
}

ready=0
for _ in $(seq 1 100); do
  if curl -fsS -H "Authorization: Bearer $token" "$base/v1/info" >/dev/null 2>&1; then
    ready=1
    break
  fi
  sleep 0.05
done
if [ "$ready" -ne 1 ]; then
  echo "PTY test server did not become ready" >&2
  exit 1
fi

tmux new-window -t "$session" -n tui \
  "$run_env '$binary' --data-dir '$test_root/data' --workspace '$test_root/workspace' --trust-project attach '$base' --token '$token'"
# Keys typed before the TUI has drawn its chat are lost: wait for the chat's
# model in its status line, however long a busy machine takes to start it.
wait_for 'Echo 1' "The TUI did not attach to the server"
tmux send-keys -l -t "$session":tui.0 '/terminal'
tmux send-keys -t "$session":tui.0 Enter
wait_for 'ctrl+] or f12 chat' "/terminal did not open the terminal"
tmux send-keys -l -t "$session":tui.0 "printf 'TMUX_TUI_PTY\\n'"
tmux send-keys -t "$session":tui.0 Enter
found=0
for _ in $(seq 1 100); do
  pane="$(tmux capture-pane -p -t "$session":tui.0)"
  if echo "$pane" | grep -q 'TMUX_TUI_PTY'; then
    found=1
    break
  fi
  sleep 0.05
done
if [ "$found" -ne 1 ]; then
  echo "The full-screen TUI terminal did not render child PTY output" >&2
  exit 1
fi

# Detach to chat, re-open, and require the server replay to reconstruct the
# child terminal. Killing the client pane afterwards must still leave the PTY.
# tmux sends Ctrl+] as the legacy GS byte, which must still lead back.
tmux send-keys -t "$session":tui.0 'C-]'
detached=0
for _ in $(seq 1 200); do
  pane="$(tmux capture-pane -p -t "$session":tui.0)"
  if echo "$pane" | grep -q 'Terminal detached'; then
    detached=1
    break
  fi
  sleep 0.05
done
if [ "$detached" -ne 1 ]; then
  echo "$pane" >&2
  echo "Ctrl+] did not return from the terminal to the chat" >&2
  exit 1
fi
tmux send-keys -l -t "$session":tui.0 '/terminal'
tmux send-keys -t "$session":tui.0 Enter
# The chat shows none of the terminal's output: only the server's replay of it
# into the reopened terminal can bring the line back. That takes under a second
# on a busy machine: one that takes 10 waited for a timeout or a retry.
reopened="$(date +%s)"
wait_for 'TMUX_TUI_PTY' "The TUI did not reconstruct PTY output after detach/reconnect"
replayed="$(($(date +%s) - reopened))"
if [ "$replayed" -gt 10 ]; then
  echo "The TUI took $replayed s to reconstruct PTY output after detach/reconnect" >&2
  exit 1
fi

# A program that turns on application cursor keys (vim, less, htop) reads the
# arrows as ESC O A, as the xterm-256color entry says they are sent.
tmux send-keys -l -t "$session":tui.0 "printf '\\033[?1h'; printf 'APP_''MODE\\n'; cat -v"
tmux send-keys -t "$session":tui.0 Enter
wait_for 'APP_MODE' "The program never started"
tmux send-keys -t "$session":tui.0 Up
tmux send-keys -l -t "$session":tui.0 'a'
tmux send-keys -t "$session":tui.0 Enter
wait_for '\^\[OAa' "Up did not reach a program in application cursor mode as ESC O A"
tmux send-keys -t "$session":tui.0 C-d

# The same after that switch has left the server's two-megabyte buffer and the
# terminal is opened again: the replay brings the mode back.
tmux send-keys -l -t "$session":tui.0 "clear; printf '\\033[?1h'; seq 1 400000; printf 'SEQ_''DONE\\n'; cat -v"
tmux send-keys -t "$session":tui.0 Enter
wait_for 'SEQ_DONE' "The long output never finished"
tmux send-keys -t "$session":tui.0 'C-]'
wait_for 'Terminal detached' "Ctrl+] did not return from the terminal to the chat"
tmux send-keys -l -t "$session":tui.0 '/terminal'
tmux send-keys -t "$session":tui.0 Enter
wait_for 'SEQ_DONE' "The TUI did not replay the long output"
tmux send-keys -t "$session":tui.0 Up
tmux send-keys -l -t "$session":tui.0 'b'
tmux send-keys -t "$session":tui.0 Enter
wait_for '\^\[OAb' "A replay past the buffer lost the program's application cursor mode"
tmux send-keys -t "$session":tui.0 C-d
tmux kill-pane -t "$session":tui.0

python3 "$PWD/scripts/test_pty_ws.py" "$base" "$token"

for _ in $(seq 1 100); do
  if ! curl -fsS "$base/healthz" >/dev/null 2>&1; then
    echo "PTY tmux end-to-end test passed"
    exit 0
  fi
  sleep 0.05
done
echo "PTY server did not stop after cleanup test" >&2
exit 1
