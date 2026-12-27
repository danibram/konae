# App settings

The editor keeps an app's configuration in the **Settings** tab. Its sections are the same before and after the first deploy. On a narrow screen, open **More > Settings** and choose the section from the list at the top.

## Where each option is

| To change | Open | Applies |
| --- | --- | --- |
| Rename the app | Settings > General | On the live app at the next deploy |
| The address that receives notices to the owner | Settings > General | No deploy needed |
| Who can open the app | Settings > Access > Rules | At once on a published app |
| Who can run each action | Settings > Access > Rules | At the next deploy |
| Whether the app has accounts | Settings > Access > Users | No deploy needed |
| Who can create an account | Settings > Access > Users | No deploy needed |
| Passkeys and Continue with Google | Settings > Access > Users | No deploy needed |
| Invitations, account verification, suspensions and lost passkeys | Settings > Access > Users | No deploy needed |
| The app's address, your own domain or a path address | Settings > Addresses | No deploy needed |
| File uploads, and who can read them | Settings > Features > File storage | No deploy needed |
| See the files people uploaded | Uploads > Live app | Read only |
| Search engines, the link preview image and the canonical address | Settings > Features > Search listing | No deploy needed |
| Calls to other services, incoming routes, functions, documents and OCR | Settings > Features | No deploy needed |
| Searchable columns | Settings > Features > Search app data | At the next deploy |
| Keys and secrets for other services, API keys and device credentials | Settings > Connections | No deploy needed |
| Put the app in maintenance, or delete it | Settings > General | No deploy needed |
| Export and import | Settings > Move the app | No deploy needed. Import needs a published app |
| Back up and restore the app's rows | Data > Live app > Backups | No deploy needed |

"No deploy needed" means that a switch applies when you turn it, and any other field applies when you save it.

The browser's address names the open tab and section, such as `#settings/users`, so you can bookmark it or send it to yourself.

A section with an unsaved change shows a dot. The change stays there while you use other tabs, and until you save it, discard it or close the page.

## Delete an app

Open **Settings > General**, choose **Delete the app** and type the app's name. This stops its address and removes everyone's access, yours included. The installation keeps the data, but you cannot open the app again, so [export the app folder](./take-the-app-elsewhere.md) first if you may want it back. You can also delete an app that is in maintenance. To stop visitors for a while and keep everything, use **Put in maintenance** in the same section.

## Restore a backup

Open **Data > Live app > Backups** to create a backup or restore one. Konae backs up the live rows before a restore and before an import, so you can go back.

## Before the first deploy

An app that is not published has no accounts, address or features to change yet. The first deploy asks who can open the app, who can create an account and how people sign in. It also turns on the features the app's files use. The rules for each action, the name and searchable columns are part of the draft, so you can set them at any time. Before the first deploy, who can open the app is part of the draft too.

## The same options from an agent

An outside agent reads and changes the same options over the owner's MCP.

| Section | Read | Change |
| --- | --- | --- |
| Signup and sign-in under Users, and Features | `modules_read` | `module_set` |
| General | `contact_email_read`, `maintenance_read` | `contact_email_set`, `maintenance_set`, `project_delete` |
| Addresses | `domain_read`, `path_read` | `hostname_set`, `domain_set`, `path_set` |
| Connections | `secrets_list`, `api_keys_list` | `secret_set`, `api_keys_create` |
| Move the app | `project_inspect` | `project_export`, `project_import` |

[Manage app modules](./manage-modules.md) covers the modules behind Features and Users.
