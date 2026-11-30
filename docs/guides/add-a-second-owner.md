# Add a second owner

The operator issues an invitation code with the server binary. The new person creates their owner account with that code.

## Before you start

- **Operator access.** Only the operator can issue a code. You need a shell on the machine that holds the installation's `KONAE_DATA_DIR`. The commands work while Konae runs.
- **The editor's origin.** It is `http://localhost:4173` under `bun run dev:local`, `http://app.localhost:8080` under Compose, and `https://app.<domain>` on an installation with `KONAE_DOMAIN` set.

## Steps

1. **Issue the code.** Run `owner-code-create` with the server binary, the `konae` binary that runs Konae. Pick the line for your installation.

    Under `bun run dev:local`, from the repository root:

    ```sh
    KONAE_DATA_DIR=data/kernel-local kernel-rs/target/debug/konae owner-code-create --expires-in 14d --note "For Ada"
    ```

    Under Compose:

    ```sh
    docker compose exec --user konae kernel konae owner-code-create --expires-in 14d --note "For Ada"
    ```

    For the container named `konae` in the [Docker quick start](../../README.md#run-it-in-docker):

    ```sh
    docker exec --user konae konae konae owner-code-create --expires-in 14d --note "For Ada"
    ```

    The command prints the code once, with its ID and expiry.
2. **Send the code.** Send it to the person over a channel you trust. It creates one account.
3. **Create the account.** The person opens `<editor origin>/_konae/owner/login`, presses **Create owner account**, and enters their email, a password and the code.

    From a terminal, the same step is `konae login` with the code. Replace `--url` with your editor's origin, such as `http://app.localhost:8080` under Compose or `http://localhost:8787` for the Docker quick start.

    ```sh
    KONAE_INVITATION_CODE='<code>' KONAE_EMAIL=ada@example.com KONAE_PASSWORD=... \
    bun run konae -- login --dir ./my-app --url http://localhost:4173
    ```

4. **Verify the email, if the installation asks.** Under `KONAE_ACCOUNT_VERIFICATION=required`, the account stays pending until the person opens the verification link in their email.

## Check it worked

Read the code back with `owner-code-list`, run the way step 1 ran `owner-code-create`. Under Compose that is:

```sh
docker compose exec --user konae kernel konae owner-code-list
```

The row for the code moves from `open` to `used` and shows the new owner's email with that account's state. Under verification the state is `pending` until the link is opened. A code that stays `open` was never entered.

The new owner signs in at the same page, and `session_inspect` shows what their credential may do.

## More on each step

**Why only the operator.** The owners of an installation are the operator's decision ([ADR-0003](../adr/0003-an-account-proves-its-email-before-it-holds-a-session.md)). No owner tool and no editor button issues a code.

**The setup key.** It creates the first owner only. After the first code is issued, it creates no account, and revoking every code does not bring it back.

**The commands.** `owner-code-create`, `owner-code-list` and `owner-code-revoke` belong to the `konae` server binary and need the `KONAE_DATA_DIR` of the running installation. The TypeScript CLI does not run them. `bun run konae -- owner-code-create` refuses and prints the server-binary command to run instead.

**Expiry.** `--expires-in` takes hours or days, from `1h` to `90d`. The code works once.

**Login from a terminal.** `login` saves a 24-hour token in the folder. On a local Konae, add `--verify-from data/kernel-local/mailbox.jsonl` to `login` to answer the verification link in the same run.

**Undo.** Revoke a code that was never used with `owner-code-revoke <id>`. Suspend the owner of a used code with `owner-account-suspend <email>`.

## Read next

- [Owner admission](../operate.md#owner-admission)
- [Invite people](./invite-people.md)
- [MCP tools and guide topics](../mcp-tools.md)
