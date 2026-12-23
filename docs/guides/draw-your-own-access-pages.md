# Draw your own access pages

Replace Konae's sign-in, invitation and password pages in a public app with three HTML files and one script.

## Before you start

- **A public app.** A private app always shows Konae's pages, because nothing of the app loads before a person signs in.
- **App accounts on.** The first publish of an app that calls `miniapp.auth` turns on the `auth` module. `modules_read` shows its state.
- **A way to try it.** Use `konae dev` or a published Deployment. The editor preview has one page and no accounts, so it cannot open these files.

You can add one file and leave the others out. Konae keeps showing its own page for each file the app lacks.

The paths below start at the app's sources. In a folder made with `konae init`, that is `app/`, so the first file is `app/pages/auth/sign-in.html`. The class names come from the template's `styles.css`. That file also holds `[hidden] { display: none !important; }`, which the script needs to hide a form.

## Steps

1. **Add the sign-in page.** Create `pages/auth/sign-in.html`. A page under `pages/` holds body markup, and the build adds the app's styles and script. Every control starts hidden until the script knows what the app offers.

    ```html
    <title>Sign in</title>
    <main class="ui-page" data-access="sign-in">
      <h1 class="ui-title">Sign in</h1>
      <p data-part="error" role="alert"></p>
      <p data-part="note" role="status"></p>

      <button type="button" class="ui-button" data-part="passkey" hidden>Sign in with a passkey</button>
      <button type="button" class="ui-button" data-part="google" hidden>Continue with Google</button>

      <form class="ui-form" data-part="password" hidden>
        <label class="ui-field">Email <input class="ui-input" name="email" type="email" autocomplete="email" required></label>
        <label class="ui-field">Password <input class="ui-input" name="password" type="password" autocomplete="current-password" required></label>
        <button class="ui-button ui-button-primary">Sign in</button>
        <a href="password.html">Forgot your password?</a>
      </form>

      <form class="ui-form" data-part="sign-up" hidden>
        <h2>Create an account</h2>
        <label class="ui-field">Email <input class="ui-input" name="email" type="email" autocomplete="email" required></label>
        <label class="ui-field" data-part="new-password">Password, at least 8 characters <input class="ui-input" name="password" type="password" minlength="8" autocomplete="new-password" required></label>
        <button class="ui-button">Create account</button>
      </form>

      <form class="ui-form" data-part="passkey-sign-up" hidden>
        <h2>Create an account without email</h2>
        <label class="ui-field">Your name <input class="ui-input" name="name" maxlength="100" autocomplete="name" required></label>
        <button class="ui-button">Create account with a passkey</button>
      </form>

      <p data-part="invited-only" hidden>Only invited people can create an account. Open the link in your invitation email.</p>
    </main>
    ```

2. **Add the invitation page.** Create `pages/auth/invitation.html`.

    ```html
    <title>Your invitation</title>
    <main class="ui-page" data-access="invitation">
      <h1 class="ui-title">Your invitation</h1>
      <p data-part="error" role="alert"></p>
      <p data-part="note" role="status">Reading your invitation.</p>

      <button type="button" class="ui-button" data-part="passkey" hidden>Accept with a passkey</button>
      <button type="button" class="ui-button" data-part="google" hidden>Accept with Google</button>

      <form class="ui-form" data-part="password" hidden>
        <label class="ui-field">Choose a password, at least 8 characters <input class="ui-input" name="password" type="password" minlength="8" autocomplete="new-password" required></label>
        <button class="ui-button ui-button-primary">Accept and enter</button>
      </form>

      <button type="button" class="ui-button" data-part="sign-in" hidden>Sign in</button>
    </main>
    ```

3. **Add the password page.** Create `pages/auth/password.html`. It asks for a recovery link. It also sets the password when a recovery or verification link opens it.

    ```html
    <title>Your password</title>
    <main class="ui-page" data-access="password">
      <h1 class="ui-title">Your password</h1>
      <p data-part="error" role="alert"></p>
      <p data-part="note" role="status"></p>

      <form class="ui-form" data-part="request" hidden>
        <label class="ui-field">Email <input class="ui-input" name="email" type="email" autocomplete="email" required></label>
        <button class="ui-button ui-button-primary">Send link</button>
      </form>

      <form class="ui-form" data-part="choose" hidden>
        <label class="ui-field">New password, at least 8 characters <input class="ui-input" name="password" type="password" minlength="8" autocomplete="new-password" required></label>
        <button class="ui-button ui-button-primary">Save and enter</button>
      </form>

      <p><a href="sign-in.html">Back to sign in</a></p>
    </main>
    ```

4. **Add the script.** Create `access.js` beside `app.js`.

    ```js
    const pages = { 'sign-in': signInPage, invitation: invitationPage, password: passwordPage };

    // Answers false on every page that is not an access page.
    export function startAccessPage() {
      const page = document.querySelector('[data-access]');
      if (!page) return false;
      void attempt(() => pages[page.dataset.access]());
      return true;
    }

    const part = (name) => document.querySelector(`[data-part="${name}"]`);
    const show = (name, visible = true) => { part(name).hidden = !visible; };
    // textContent writes plain text, so an email, an app name or a refusal cannot add markup.
    const say = (name, text) => { part(name).textContent = text; };

    // Runs one step and shows the refusal of the Kernel or the SDK as it is.
    async function attempt(step, controls = []) {
      say('error', '');
      for (const control of controls) control.disabled = true;
      try {
        await step();
      } catch (error) {
        say('error', error.message);
      } finally {
        for (const control of controls) control.disabled = false;
      }
    }

    function onSubmit(name, step) {
      const form = part(name);
      form.addEventListener('submit', (event) => {
        event.preventDefault();
        const values = Object.fromEntries(new FormData(form));
        void attempt(() => step(values), form.querySelectorAll('button'));
      });
    }

    function onClick(name, step) {
      const button = part(name);
      button.addEventListener('click', () => void attempt(step, [button]));
    }

    async function signInPage() {
      const { auth } = miniapp;
      if ((await auth.session()).role !== 'anonymous') return auth.continueToApp();
      const offered = await auth.options();

      show('passkey', offered.passkey);
      show('google', offered.google);
      show('password', offered.password);
      show('sign-up', offered.emailSignup);
      show('passkey-sign-up', offered.passkeySignup);
      show('invited-only', offered.signup === 'invitation');
      if (offered.verifiesEmail) part('new-password').remove();

      onClick('passkey', async () => { await auth.signInWithPasskey(); await auth.continueToApp(); });
      onClick('google', () => auth.signInWithGoogle());
      onSubmit('password', async ({ email, password }) => {
        await auth.signInWithPassword({ email, password });
        await auth.continueToApp();
      });
      onSubmit('sign-up', async ({ email, password }) => {
        const result = await auth.signUp({ email, password });
        if (result.status === 'signed-in') return auth.continueToApp();
        say('note', result.message);
        show('sign-up', false);
      });
      onSubmit('passkey-sign-up', async ({ name }) => {
        await auth.signUpWithPasskey({ name });
        await auth.continueToApp();
      });
    }

    async function invitationPage() {
      const { auth } = miniapp;
      say('note', '');
      const link = await auth.readLink();
      if (link?.purpose !== 'invitation') {
        say('note', 'This page needs the link from your invitation email.');
        return;
      }
      if (link.status === 'signup-closed') {
        say('note', `${link.app} is not accepting ${link.email} now. Ask the person who invited you.`);
        return;
      }
      if (link.status === 'existing-account') {
        say('note', `${link.email} already has an account in ${link.app}.`);
        show('sign-in');
        onClick('sign-in', () => auth.signIn());
        return;
      }

      const offered = await auth.options();
      say('note', `Create the account for ${link.email} in ${link.app}.`);
      show('passkey', offered.passkey);
      show('google', offered.google);
      show('password', offered.password);

      onClick('passkey', async () => { await auth.completeLink({ method: 'passkey' }); await auth.continueToApp(); });
      onClick('google', () => auth.completeLink({ method: 'google' }));
      onSubmit('password', async ({ password }) => {
        await auth.completeLink({ password });
        await auth.continueToApp();
      });
    }

    async function passwordPage() {
      const { auth } = miniapp;
      const link = await auth.readLink();
      if (!link) {
        say('note', 'Enter the email of your account to get a link.');
        show('request');
        onSubmit('request', async ({ email }) => {
          const { message } = await auth.requestPasswordReset({ email });
          say('note', message);
        });
        return;
      }

      say('note', link.purpose === 'verification'
        ? 'Choose a password to confirm your email.'
        : 'Choose a new password. Your other sessions end.');
      show('choose');
      onSubmit('choose', async ({ password }) => {
        await auth.completeLink({ password });
        await auth.continueToApp();
      });
    }
    ```

5. **Start it from `app.js`.** Every page of the app loads the same script, so the code of the home page must not run on an access page. Move that code into a function in `home.js`, then make `app.js` choose:

    ```js
    import { startAccessPage } from './access.js';
    import { startApp } from './home.js';

    if (!startAccessPage()) await startApp();
    ```

6. **Open the page from the app.** Call `miniapp.auth.signIn()` from a button. It opens `/_konae/login`, which now shows your page, and returns the person to where they pressed it.

    ```js
    document.querySelector('#enter').addEventListener('click', () => miniapp.auth.signIn());
    ```

7. **Run it.** Use `konae dev --dir <folder>`, then publish as usual.

## What the script handles

- **The owner's settings.** `options()` says which methods and which signup the app offers at this address. When the owner changes them, the page follows without a deploy.
- **A link by email.** Where the installation verifies email, `options()` answers `verifiesEmail: true` and the signup form drops the password. `signUp()` then answers `link-sent` with a message. Show that message as it is, because it does not reveal whether the email has an account. The link opens `password.html`, where the person chooses the password.
- **Refusals.** Each call rejects with the sentence to show, such as `Email or password is incorrect.` or `This link is invalid, expired or already used.` The form stays open so the person can try again.
- **Text from people.** `textContent` writes an email, a name or an app name as plain text. Do not put them in `innerHTML`.
- **The way back.** `continueToApp()` opens the page the person asked for before signing in. After an email link it opens the front page.
- **An invited person with an account.** `readLink()` answers `existing-account`, and the page offers sign-in instead.
- **Path addresses.** Links between the pages are relative, so they also work under `/p/<name>/`.

## Check it worked

- Open `/_konae/login` signed out. The address changes to `/auth/sign-in.html`.
- Sign in from a page other than the front page and check that you return to it.
- Ask for a recovery link. On `konae dev`, `konae events --dir <folder>` lists the email with its link.
- Invite an address and open its link. [Invite people](./invite-people.md) has the steps.
- Change **Settings > Access > Sign-in** on the published app and reload the page.
- Turn on Google only after its [client is set](../accounts-and-access.md#sign-in-with-google), then sign in once with it.

If a page fails, delete its file and publish. Konae's page returns, and the links already sent keep working.

## Read next

- [Accounts and access](../accounts-and-access.md)
- [The `miniapp.auth` reference](../sdk.md#app-accounts-auth), with every call and refusal
- [Apps may draw their own access screens](../adr/0026-apps-may-draw-their-own-access-screens.md), the decision and its limits
