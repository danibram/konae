# Owner passkeys and installation totals

[ADR-0024](../adr/0024-owner-passkeys-and-installation-access.md) limits the dashboard to totals. [Operate an installation](../operate.md#owner-passkeys-and-installation-counts) explains how to enroll a key and grant access.

## Implementation

- [x] Add discoverable passkeys to native owner accounts. Keep admission, verification, password sign-in and Clerk behavior intact. Use the existing owner UUID and the usual session cookie.
- [x] Bind each [WebAuthn](https://www.w3.org/TR/webauthn-3/#sctn-rp-operations) challenge to its purpose and browser. Require user verification. Expire challenges after two minutes or a process restart. Require a live owner session and password confirmation for enrollment and removal.
- [x] Grant dashboard access automatically to the first native owner's first passkey. Keep additional grants and revocations in the operator CLI. Check the owner, session and approved key for each read. Log key changes, grants and successful reads.
- [x] Show only counts of owners, projects, Deployments and app databases. Local installations check for the main database file. S3 installations use the publication and storage catalogs without opening sleeping apps.
- [x] Clear dashboard grants on suspension and remove keys on account recovery. Clear owner passkeys and grants on full restore to prevent a copy from restoring revoked keys. App exports carry neither.

## Verification

Run the following from the repository root with Chromium installed for Playwright.

```sh
cargo build --locked --manifest-path kernel-rs/Cargo.toml -p konae
cargo test --locked --manifest-path kernel-rs/Cargo.toml -p konae owners::
bun tests/smoke/owner-passkeys.ts
```

Run the same test with `rustfs` and `mc` on your path to exercise the S3 writer lock. The test checks that registration, dashboard reads and removal finish and write their audit entries. It also checks that the grant survives a restart.

```sh
python3 tests/smoke/with-rustfs.py bun tests/smoke/owner-passkeys.ts
```

The [browser test](../../tests/smoke/owner-passkeys.ts) uses a virtual authenticator, two owners, a draft and a published app. It checks password confirmation, sign-in, replay, origin checks, bearer rejection, grants, the exact four response fields, revocation and key removal. The [dashboard tests](../../kernel-rs/konae/src/owners/passkeys/dashboard.rs) cover upgrades, enrollment order, revocation across restarts, suspension, password recovery and the durable catalog.

Before release, test real synced passkeys and hardware keys over HTTPS. Restore an older installation copy after revoking a key and confirm the owner must enroll again. Verify the totals against a live S3 installation with a sleeping app.
