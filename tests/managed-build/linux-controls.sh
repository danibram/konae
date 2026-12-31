#!/usr/bin/env bash
set -euo pipefail

# Run in a transient systemd service with its own mount namespace and cgroup.
group=$(cut -d: -f3 /proc/self/cgroup)
case "$group" in /system.slice/konae-ci47-*.service) ;; *) echo "Run bun run test:managed from the repository root on the Mac." >&2; exit 2 ;; esac
root=/sys/fs/cgroup$group
[[ $(stat -fc %T "$root") == cgroup2fs ]]
[[ $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
mkdir "$root/manager"
echo $$ > "$root/manager/cgroup.procs"
echo '+cpu +pids +memory' > "$root/cgroup.subtree_control"
scratch=$(mktemp -d)
chmod 711 "$scratch"
cd "$scratch"
mkdir input source
printf 'fixture\n' > source/marker
mount --bind source input
mount -o remount,bind,ro input
[[ $(findmnt -no VFS-OPTIONS -M "$scratch/input") == ro,* ]]

for job in a b; do
  mkdir "$root/$job" "$job"
  echo '100000 100000' > "$root/$job/cpu.max"
  echo 2147483648 > "$root/$job/memory.max"
  echo 32 > "$root/$job/pids.max"
  [[ $(< "$root/$job/cpu.max") == '100000 100000' ]]
  [[ $(< "$root/$job/memory.max") == 2147483648 && $(< "$root/$job/pids.max") == 32 ]]
  uid=41001
  [[ $job == a ]] || uid=41002
  mount -t tmpfs -o "size=2g,mode=0700,uid=$uid,gid=$uid,nosuid,nodev,noexec" tmpfs "$job"
  [[ $(( $(stat -f -c %S "$job") * $(stat -f -c %b "$job") )) -eq 2147483648 ]]
  (
    echo "$BASHPID" > "$root/$job/cgroup.procs"
    # shellcheck disable=SC2016
    exec setpriv --reuid="$uid" --regid="$uid" --clear-groups --no-new-privs sh -ec '
      test "$(cat input/marker)" = fixture
      echo "$1" > "$1/marker"
      sleep 60 &
      echo "$!" > "$1/child"
      while [ ! -e "$1/finish" ]; do sleep 0.1; done
      kill "$!"
      wait || true
      echo finished > "$1/result"
    ' sh "$job"
  ) &
  if [[ $job == a ]]; then first=$!; else second=$!; fi
done

for job in a b; do
  for ((i=0;i<100;i++)); do [[ -s $job/child ]] && break; sleep .05; done
  [[ $(< "$job/marker") == "$job" ]]
  grep -Fx "$(< "$job/child")" "$root/$job/cgroup.procs" >/dev/null
done
if setpriv --reuid=41001 --regid=41001 --clear-groups test -r b/marker; then exit 1; fi
# A bounded write exceeds the small test mount by one MiB.
mkdir small
mount -t tmpfs -o size=1m,nosuid,nodev,noexec tmpfs small
if LC_ALL=C dd if=/dev/zero of=small/quota bs=1M count=2 2>quota.err; then exit 1; fi
grep -F 'No space left on device' quota.err
[[ $(stat -c '%s' small/quota) -le 1048576 ]]
echo 1 > "$root/a/cgroup.kill"
wait "$first" || true
for ((i=0;i<100;i++)); do grep -qx 'populated 0' "$root/a/cgroup.events" && break; sleep .05; done
grep -Fx 'populated 0' "$root/a/cgroup.events"
grep -Fx 'populated 1' "$root/b/cgroup.events"
touch b/finish
wait "$second"
[[ $(< b/result) == finished && $(< b/marker) == b ]]
printf 'peer completed; tmpfs.bytes=2147483648 cpu.max=%s memory.max=%s pids.max=%s\n' \
  "$(< "$root/b/cpu.max")" "$(< "$root/b/memory.max")" "$(< "$root/b/pids.max")"
