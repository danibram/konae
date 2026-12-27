#!/usr/bin/env bash
# Run only against the temporary volume and loopback MinIO created by upgrade.py.
set -euo pipefail
case "${0##*/}" in
  previous) image=$PREVIOUS_IMAGE ;;
  candidate) image=$CANDIDATE_IMAGE ;;
  *) exit 2 ;;
esac
[[ "$image" =~ @sha256:[a-f0-9]{64}$ || ("${0##*/}" == candidate && "$image" =~ ^sha256:[a-f0-9]{64}$) ]]
[[ "$KONAE_STORAGE_S3_ENDPOINT" == http://127.0.0.1:* && "$KONAE_STORAGE_S3_BUCKET" == konae-test ]]
args=()
for name in BIND DOMAIN HOST_SUFFIX PUBLIC_ORIGIN SETUP_KEY MAIL_TRANSPORT COPY_INTERVAL_SECONDS \
  KERNEL_PORT APP_IDLE_SECONDS STORAGE_SWEEP_SECONDS STORAGE_SECRET STORAGE_LEASE_SECONDS STORAGE_BOOTSTRAP STORAGE_S3_ENDPOINT \
  STORAGE_S3_BUCKET STORAGE_S3_ACCESS_KEY STORAGE_S3_SECRET_KEY; do
  args+=(-e "KONAE_$name")
done
exec docker run --rm --network host --user "$(id -u):$(id -g)" \
  -v "$KONAE_DATA_DIR:/data" -e RUST_MIN_STACK "${args[@]}" "$image" "$@"
