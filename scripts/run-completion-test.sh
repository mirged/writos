#!/usr/bin/env bash
# Boot WritOS and check Tab completion and relative paths: type command lines
# with real Tab keys in them, and read what the commands wrote off the disk.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
NAME=run-completion-test
SOURCE_DISK="${DISK:-${ROOT}/build/disk.img}"
DISK="${ROOT}/build/completion.img"
LOG="${ROOT}/build/completion.log"
PORT="${PORT:-45497}"
ACCEL="${ACCEL:--accel kvm -accel tcg}"
MONITOR_DELAY=0.05
source "${ROOT}/scripts/lib/guest.sh"

require_files "${ISO}" "${SOURCE_DISK}"
cp "${SOURCE_DISK}" "${DISK}"
boot_guest
wait_for_shell

# Completion looks at the disk as it is when Tab is pressed, so what a line
# completes has to exist before the line is typed.
run $'wc /home/exa\thel\tc > /tmp/sf11.txt'
run $'true; ech\ttab-command | gre\ttab > /tmp/sf12.txt'
run 'mkdir "/tmp/zz dir"; write "/tmp/zz dir/x.txt" spaced'
run $'cat /tmp/zz\tx\t> /tmp/sf13.txt'
run $'cat "/tmp/zz\tx\t> /tmp/sf14.txt'
run $'cd $HOME/exa\t'
run $'pwd > ../../tm\tsf15.txt; cc ./hello.c > ../../tmp/sf16.txt; cc ../exam\thello.c >> ../../tmp/sf16.txt'
run $'cd ..\texa\t; tree . > /tmp/sf17.txt; tree .. >> /tmp/sf17.txt'
run 'cp /system/commands/tree.nxf /tmp/walk.nxf; cd /tmp; ./walk /home/examples > sf18.txt; rm walk.nxf; cd'

monitor "screendump ${ROOT}/build/completion.ppm"
shutdown_guest

check "Tab completes a path below another directory" sf11.txt "/home/examples/hello.c"
check "Tab completes commands after ; and |" sf12.txt "tab-command"
check "Tab escapes a space in a name" sf13.txt "spaced"
check "Tab completes inside quotes" sf14.txt "spaced"
check "cd to a completed \$HOME path; redirect to a relative one" sf15.txt "/home/examples"
check "cc takes ./file" sf16.txt "hello, world"
check "tree takes ." sf17.txt "tree: /home/examples"
check "tree takes .." sf17.txt $'tree: /home\n'
check "./program without .nxf" sf18.txt "tree: /home/examples"
if [[ "$("${ROOT}/scripts/disk" cat "${DISK}" /tmp/sf16.txt)" != *"hello, world"*"hello, world"* ]]; then
    echo "${NAME}: FAIL -- cc ../examples/hello.c did not run" >&2
    fail=1
fi
if plain_log | grep -q "kernel panic\|fatal exception"; then
    echo "${NAME}: FAIL -- a panic or fatal exception appeared" >&2
    fail=1
fi
(( fail == 0 )) || { echo "${NAME}: FAIL" >&2; exit 1; }
echo "${NAME}: PASS"
