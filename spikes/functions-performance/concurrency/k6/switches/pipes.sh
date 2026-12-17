#!/usr/bin/env bash
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
gcc -O2 -Wall -Werror "$(dirname "$0")/pipes.c" -o "$tmp/pipes"
printf 'round\tmode\treads\twall_us\tparent_cpu_us\tchild_cpu_us\tparent_vol\tchild_vol\n'
for i in {0..11}; do
  for j in {0..3}; do
    mode=$(( (i / 2 + (i % 2 == 0 ? j : 3-j)) % 4 ))
    taskset -c 0-5 "$tmp/pipes" "$mode" 16000 "$i"
  done
done
