# Club

Club is a members-only book club. The owner invites people by email. Members propose books with a cover image that every member sees, and keep private notes that only they can open. An organizer, whom the owner promotes, schedules the next meeting, marks a book finished and removes books. The app runs as a private Deployment with the Invitation only Signup Policy, and an export moves it to a second Kernel with its accounts, rows, files and rules.

## Files

| File | What it holds |
| --- | --- |
| `index.html`, `styles.css`, `app.js` | The page. `app.js` calls only `miniapp.auth`, `miniapp.actions`, `miniapp.files.upload` and `miniapp.files.url`, plus `fetch` and `<img>` on `/_konae/files/<id>`. `styles.css` copies the design system's tokens as plain CSS and follows the system theme. |
| `schema.sql` | `members` (user ID, display name, role), `books` (title, author, cover file ID, status, meeting date) and `notes` (owner, book, file ID). |
| `actions.json` | Ten authenticated Server Actions. Every query names a `LIMIT`. `books.schedule`, `books.finish` and `books.remove` check `role = 'organizer'` in their `WHERE`, and `books.schedule` also checks that no other book is being read. `books.propose` and `notes.add` check that the caller joined. Each of these five declares a guard. |
| `tests/portable-permission.json` | Synthetic actor and row-rule expectations used by replay after export and import. It travels with the app folder and stays out of `dist/`. |
| `replay.ts` | Starts two Kernels, runs every flow below, asserts the results and the refusals, and removes both Kernels and their data when it exits. |

## Platform parts it uses

- A Private Deployment, published by `publishLocal` in `scripts/konae.ts`, the function behind `konae publish`, as Invitation only from `konae.json`'s `signupPolicy`, then a republish that names another policy.
- `app_invitations_create`, the development mailbox and `POST /_konae/auth/accept`.
- `miniapp.files.upload` with and without `visibility: "public"`, and `GET /_konae/files/<id>` with the app session cookie, as an `<img>` source for covers and a `fetch` for notes, under the app's Content Security Policy.
- `api_keys_create` with `files: ["public"]`, used with `Authorization: Bearer`.
- Roles in SQL. The owner promotes an organizer with `database_execute` after finding her user ID with `app_users_list`.
- `POST /_konae/auth/recover` and `POST /_konae/auth/reset`.
- `project_export`, then `McpClient.upload` with `component`, and a first release with `initialPackage` on a second Kernel under a second owner.
- `konae contract` and `konae conform`.

## Run the replay

From the repository root, with Bun, Cargo and Google Chrome installed:

```sh
KONAE_SHOWCASE_PORT=19472 bun run examples/showcase/club/replay.ts
```

The replay builds the Kernel with `cargo build --offline`. The origin Kernel listens on `KONAE_SHOWCASE_PORT` (default 19470) and the destination on the next port. Both use `KONAE_MAIL_TRANSPORT=development`, and the replay reads links from each Kernel's `mailbox.jsonl`. It reports the source fixture digest separately from the active artifact release. After import, it creates new app sessions and checks both the allowed and denied rows. Set `KONAE_SHOWCASE_SCREENSHOTS` to a directory to keep a light and a dark screenshot, and `KONAE_SHOWCASE_BROWSER=0` to skip Chrome. The replay prints one `PASS` line per flow and a JSON report of every refusal it observed, and exits 0 when all of them pass.

The replay passes a `Config` directly to `publishLocal`, without first writing `konae.json`. In that path the first Signup Policy comes from `project.manifest.signupPolicy`. Turning `auth` on in `modules` only enables the module and leaves its policy at the private app default, `closed`. The replay declares `invitation` in the manifest and keeps the unrelated republish refusal assertion.

## Publish it yourself

Against an installation where you have an owner account, such as the one `bun run dev:local` starts:

```sh
KONAE_EMAIL=you@example.com KONAE_PASSWORD=... bun run konae -- login --dir /tmp/club --url http://localhost:4173 --manage-users
bun run konae -- init --dir /tmp/club --name Club
rm -rf /tmp/club/app && mkdir /tmp/club/app
cp examples/showcase/club/{index.html,styles.css,app.js,schema.sql,actions.json} /tmp/club/app/
```

Before the first publish, set `"visibility": "private"`, `"signupPolicy": { "mode": "invitation", "allowlist": [] }` and `"modules": { "auth": { "on": true } }` in `/tmp/club/konae.json`, then run `bun run konae -- publish --dir /tmp/club`. A project published from a folder does not open in the editor, so invite people over MCP with `app_invitations_create`, which needs the `manage_users` that `--manage-users` adds. To make someone an organizer, join the club as them, then run `bun run konae -- sql --dir /tmp/club --prod "UPDATE members SET role = 'organizer' WHERE user_id = '<their account ID>'"`. `app_users_list` shows the account ID.

## What worked

- **Invitation only.** A visitor gets the Kernel's sign-in page with "Only invited people can create an account" and no signup form. A signup from an uninvited address answers 403. Three invitations reached the mailbox, and each link set a password and returned a session.
- **Private and public files.** Ben cannot read Ana's private note through `files_read` or the file read path. He reads her public cover both ways, byte for byte. `files_list` gives him the two covers and his own note. A visitor gets 401 from the file read path for a public cover, a private note and a missing ID alike.
- **Images under the policy.** Chrome signed Ben in through the Kernel's form, rendered both 120 by 180 covers from `/_konae/files/<id>`, fetched his note's text from the path `miniapp.files.url` returned and reported no policy violation in light or dark.
- **API key.** A key with `files: ["public"]` reads a cover with `image/png` and the original bytes. It gets 404 for a private note, and the runtime endpoint refuses it with 403 and says where keys work.
- **Roles.** Ana's `books.schedule` changes one row. Ben's `books.schedule`, `books.remove` and `books.finish` change none and are refused with each action's guard, and the page shows "Only an organizer can schedule a meeting, for a book on the shortlist while no other book is being read." Usage counts Ana's call under `action` and Ben's two schedules under `refused`.
- **One book at a time.** With The Dispossessed current, Ana's schedule of Solaris is refused with the schedule guard, and the list holds one current book.
- **Joining first.** Cy's `books.propose` before she joined is refused with `Join the club before proposing a book.`
- **Notes outlive their book.** When an organizer removes a book, each member's notes on it stay in their list under "A removed book", and `notes.add` on a removed book is refused with `Join the club first, and pick a book that is still on the list.`
- **No orphaned uploads.** The cover and note forms upload first and then call the action. When the action refuses, the page deletes the upload, so a refused note leaves no file counting against the quota. The replay submits a note for a removed book from Ben's page and counts his files before and after. The forms keep their button disabled while a call runs, so a double press stores one book or note.
- **Errors on the page.** The page reads every failure through one `reason(error)` helper, the same in every showcase app but starter, so `rate-limited` and an unreachable Kernel show a sentence, and opening a note while offline says so instead of leaving "Opening…". A meeting is scheduled two weeks from the organizer's own calendar day, not the UTC date.
- **Recovery.** The emailed link reset Cy's password. Her earlier session then answers "Sign in to use Konae MCP.", the old password fails, and the link works once.
- **Export and import.** The export held database, identity, files and Usage. On the destination, Ana, Ben and Cy sign in with their passwords (Cy with the new one). Ana is still organizer, the rows match, the cover and the note have the same bytes, Ben still cannot read Ana's note, and Ben's organizer mutation is still refused with its guard. Ana's origin session and the origin's API key both answer 401 there. The Signup Policy arrived as Invitation only, and the invitation history arrived as three accepted invitations.
- **Contract.** `konae conform` with Ben's session reports 0 failed and 2 skipped on the origin and again on the destination, including a guard check for each organizer action. The two skips are the guards of `books.propose` and `notes.add`. Ben has joined and the generated book exists, so conform's second identical call inserts again and cannot make the statement change nothing. The replay proves both guards itself.

## Why each organizer action declares a guard

Without a guard, a member's `books.schedule` would answer `{ changes: 0, lastInsertId: 0 }`, and three things would go wrong.

1. The page could not say why nothing happened. With the guard, the call is refused with "Only an organizer can schedule a meeting, for a book on the shortlist while no other book is being read." The sentence hedges, because one statement cannot tell a missing role from a book that does not exist or a book already being read; all three change no row.
2. Usage would count the refused calls as successful. With the guard, it counts Ana's one under `action` and Ben's two under `refused`.
3. The Action Contract would list no refusal for the role check, so `conform` would pass a backend that dropped it. The contract lists each guard, and `conform` fails a backend that answers `{ changes: 0 }` where the guard should refuse.

The predicate holds on both Kernels. Nobody without the role changed a row.

## What the platform refused or could not do

| Area | Request | Answer |
| --- | --- | --- |
| Signup Policy | A republish whose `konae.json` names Open on an app that is Invitation only | `konae publish` prints a warning that names Settings > Access > Sign-in and `module_set`, and changes nothing. A publish sets the policy only on the first release. |
| Signup Policy | `module_set` on `auth` with the publish token | The tool refuses because the token lacks `manage_users`. Changing an existing app's policy needs that permission, which the CLI's publish token lacks. |
| Invitation only | `POST /_konae/auth/signup` from an uninvited address | 403 `{"error":"This app is not accepting new accounts for this email address."}` |
| Private file | Ben's `files_read` of Ana's note | `File not found.` |
| Private file | Ben's `GET /_konae/files/<note>` with his session | 404 `{"error":"File not found."}` |
| Private Deployment | A visitor's `GET /_konae/files/<id>` for a public cover, a private note or a missing ID | 401 `{"error":"authentication-required"}` for all three. A visitor of a private app is asked to sign in before any file is looked up, and on a public app a file the visitor may not read answers 404, as a missing one. |
| File visibility | `files_upload` with `visibility: "organizers"` on the runtime endpoint | `Value is outside the allowed choices.` There is no visibility for "organizers" or "one other member", so a member cannot share a note with the organizer. |
| File visibility | `files_update` of Ben's note with `visibility: "organizers"` | `Value is outside the allowed choices.` |
| File visibility | `miniapp.files.upload(file, { visibility: "organizers" })` in Ben's page | `File visibility must be private or public.` and no file stored. |
| File lifecycle | Ana (organizer) deletes Ben's public cover with `files_delete` | `Only the person who uploaded this file may change or delete it.` An organizer is a row in the app; the Kernel knows only the uploader, so a removed book's cover stays until its uploader deletes it. |
| File lifecycle | Ana deletes Ben's private note with `files_delete` | `File not found.` |
| API key | A key with `files: ["public"]` reads a private note | 404 `{"error":"File not found."}` |
| API key | The same key on `/_konae/mcp` | 403 `{"error":"An API key works only on the app's HTTP routes and its file read path. The runtime endpoint takes an app session."}` |
| API key | `api_keys_create` naming `books.list` | `Action books.list has no HTTP route, so a key cannot call it.` A program can read covers but cannot list which books they belong to without an anonymous route, and on a private app an anonymous route is open to anyone who knows the path. |
| Roles in SQL | Ben, who has no organizer role, calls `books.schedule`, `books.remove`, `books.finish` | Each guard, such as `Only an organizer can remove a book.` `books.schedule` on a book that does not exist gets the same schedule guard. |
| Roles in SQL | Ana (organizer) calls `app_invitations_create` on the runtime endpoint | `Unknown tool or insufficient permission.` The organizer is a row in the app's database. Only the owner holds `manage_users`, so the club's organizer cannot invite a new member. |
| Roles in SQL | Promoting an organizer | An `actor` binding yields only the user ID, so the app's database never sees an email. The owner reads `app_users_list`, copies the user ID and pastes it into a `database_execute` SQL string. That tool takes no bound parameters. |
| Recovery | Cy's session from before the reset | `Sign in to use Konae MCP.` |
| Recovery | Cy signs in with the old password | 401 `{"error":"Email or password is incorrect."}` |
| Recovery | The same recovery link a second time | 410 `{"error":"This link is invalid, expired or already used."}` |
| Import | Ana's origin session cookie on the destination | `Sign in to use Konae MCP.` |
| Import | The origin's API key on the destination's file read path | 401 `{"error":"invalid-api-key"}`. `api_keys_list` on the destination shows the key "Cover mirror" with `revokedReason: "import"`. |

## Choices in the page

The organizer buttons show for every member with an "Organizers only" hint, so a member can press one and see the refusal. A real club would hide them by role. The covers and notes load through `/_konae/files/<id>`, the path `miniapp.files.url` returns, rather than `miniapp.files.list()`, because `files.list` downloads every readable file on each call. The cover uses the path directly because the page draws it in a synchronous template.
