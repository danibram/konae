# Apps may draw their own access screens

Status: accepted.

A public app often wants a sign-in form that looks like the app. Before this decision its page had to call `/_konae/auth/*` by hand, and Konae's emails always opened Konae's pages.

## Decision

Three owners share access:

| Owner | What it decides |
| --- | --- |
| Konae, always | Accounts, sessions, passkeys, email links, suspension, the signup policy, and the sign-in page in front of a private app |
| Konae by default, the app if it wants | The sign-in, signup, invitation and password screens of a public app |
| The app | Roles, profiles, teams and what each person may do |

### The SDK carries each step

`miniapp.auth` gets one call for each thing a screen does. A call never decides who may enter. It asks the Kernel, which applies the same policy, limits and answers as its own pages.

| Call | What it does |
| --- | --- |
| `options()` | Says which methods and which signup the app offers at this address, so a form follows the owner's settings without a release |
| `signInWithPassword({ email, password })`, `signInWithPasskey()` | Sign in and answer the session |
| `signUp({ email, password })`, `signUpWithPasskey({ name })` | Create an account, or send the link that confirms the email |
| `requestPasswordReset({ email })` | Sends the link, and answers the same whether or not the account exists |
| `readLink()`, `completeLink({ method, password })` | Read the invitation, verification or recovery link that opened the page, and use it |
| `continueToApp()` | Goes to the page the person asked for before signing in |

`signIn()` and `signInWithGoogle()` now return to the page that called them.

### A file replaces a screen

A public app that serves one of these files gets it in place of Konae's page, the way `404.html` works. In the sources they live under `pages/auth/`.

| Served file | Replaces |
| --- | --- |
| `auth/sign-in.html` | `/_konae/login` |
| `auth/invitation.html` | `/_konae/invitation` |
| `auth/password.html` | `/_konae/account` |

Emails keep pointing at the `/_konae/` address, which redirects. The token stays in the URL fragment, which the browser carries across the redirect and never sends to the server. Links sent before a release keep working after it.

[Draw your own access pages](../guides/draw-your-own-access-pages.md) has a complete example of the three files.

A private app always shows Konae's pages, because nothing of the app loads before a person signs in. If the app's own sign-in page asks for a sign-in, Konae shows its page, so the two never redirect to each other.

### One rule for the return address

`returnTo` is a path inside the app. The Kernel checks it in one function, and every method uses it. An address on another origin, or under `/_konae`, becomes the front page. The browser keeps the fragment, so a secret an app stores there never reaches the server. Google drops it, so a sign-in with Google sends only a client route that starts with `#/`. Email links do not carry it, because anyone can ask for a recovery email to somebody else's address.

## Consequences

The new calls are part of the SDK contract, so a published app can depend on them. They wrap routes the Kernel already serves, and moving an app keeps its screens because they are files of the app.

A custom form lets the app's code read the password a person types. That adds no access: a public app shares its origin with Konae's sign-in page and could already imitate it. Passkeys and Google do not show the app a secret.

An app with one `index.html` and a client router needs a real file for each screen it replaces. The editor preview has no accounts to create, so its calls sign in the test person.

Declaring the screens in a manifest or in a module option was rejected. Both need a stored setting, a check in the Gate and the Kernel, and a rule for when the file is missing.
