#!/bin/sh
set -eu
umask 077
src=$(cd "$(dirname "$0")" && pwd)
binary=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
test -x "$binary"
mkdir "$2"
cd "$2"
mkdir -p alpine guest/bin guest/sbin guest/dev guest/sys guest/proc guest/data guest/tmp guest/etc guest/run
while read -r hash file; do
    if [ -n "${APK_CACHE:-}" ]; then
        cp "$APK_CACHE/$file" "$file"
    else
        curl -fsSL --retry 2 "https://dl-cdn.alpinelinux.org/alpine/v3.22/main/aarch64/$file" -o "$file"
    fi
    printf '%s  %s\n' "$hash" "$file" | shasum -a 256 -c -
    case "$file" in
        linux-virt-*) tar -xzf "$file" -C alpine 'boot/vmlinuz*' 'lib/modules*' ;;
        mdadm-*) tar -xzf "$file" -C guest sbin/mdadm ;;
        *) tar -xzf "$file" -C guest --exclude='.*' ;;
    esac
done < "$src/alpine.sha256"
mv guest/bin/busybox.static guest/bin/busybox
ln -s busybox guest/bin/sh
echo "127.0.0.1 localhost" > guest/etc/hosts
cp "$src/init" guest/init
python3 "$src/modules.py"
aarch64-linux-musl-gcc -static -O2 -Wall -o guest/vsock "$src/vsock.c"
aarch64-linux-musl-strip -o guest/konae "$binary"
chmod +x guest/konae guest/init
(cd guest && find . | cpio -o -H newc > ../guest.cpio)
swiftc "$src/boot.swift" -o boot
codesign -s - --entitlements "$src/vm.plist" --force boot
