{
const button = document.querySelector("#passkey");
const accountPage = location.pathname === "/_konae/passkeys";
const fragment = new URLSearchParams(location.hash.slice(1));
const addition = accountPage && fragment.get("add");
const invitation = location.pathname === "/_konae/invitation" && fragment.get("invitation");
const token = invitation || addition || (accountPage && fragment.get("enroll"));
const purpose = invitation ? "invite" : token ? "register" : accountPage ? "add" : "login";
if (accountPage && token) history.replaceState(null, "", location.pathname);
const host = document.querySelector("#host");
if (host) host.textContent = location.host;
const help = document.querySelector("#help");
const alert = document.querySelector("#passkey-error");
const expired = "This link is no longer available. Ask the owner to check the account and send a new link.";
if (accountPage) {
  document.querySelector("#join")?.remove();
  button.textContent = addition ? "Add passkey" : token ? "Create passkey" : "Add another passkey";
  help.textContent = addition
    ? "Checking the link and your sign-in…"
    : token
    ? "Confirm on your device to open this app. Only continue if you trust the person who sent this link."
    : "Use an existing passkey first. Then choose where to save the new one.";
  button.hidden = !token || Boolean(addition);
}
async function post(data, path = "/_konae/passkeys") {
  const response = await fetch(path, {
    method: "POST", headers: {"content-type": "application/json"}, body: JSON.stringify(data)
  });
  const result = await response.json();
  if (!response.ok) {
    if (response.status === 403 && data.purpose === "register" && data.token && !addition) throw Error(expired);
    throw Object.assign(Error(result.error || "Try again."), {status: response.status});
  }
  return result;
}
async function run(action, trigger, data) {
  alert.textContent = "";
  trigger.disabled = true;
  try {
    let step = action === "password" ? await post(data, "/_konae/auth/login") : await post({purpose: action, ...data});
    while (step.options) {
      let credential;
      try {
        const key = ["register", "signup", "invite"].includes(step.purpose)
          ? await navigator.credentials.create({publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(step.options)})
          : await navigator.credentials.get({publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(step.options)});
        credential = key.toJSON();
      } catch (error) {
        if (error.name === "NotAllowedError") throw error;
        throw Error("The device could not complete the passkey request. Try again.", { cause: error });
      }
      step = await post({purpose: step.purpose, credential});
    }
    if (addition && action !== "register") await checkAddition(true);
    else if (accountPage && !token && action === "login") location.reload();
    else if (accountPage || invitation) location.replace("/");
    else location.reload();
  } catch (error) {
    if (addition && action === "register" && error.status === 403 && !await checkAddition()) return;
    alert.textContent = error.name === "NotAllowedError" ? "No passkey confirmed. Try again." : error.message;
  } finally {
    trigger.disabled = false;
  }
}

async function checkAddition(justSignedIn = false) {
  const signIn = document.querySelector("#sign-in");
  try {
    const { valid, ready, password } = await post({ purpose: "addition", token });
    signIn.hidden = !valid || ready;
    document.querySelector("#login").hidden = !password;
    button.hidden = !ready;
    help.textContent = !valid ? expired : ready
      ? "Confirm on this device to add a passkey to your account."
      : "This account already has a sign-in method. Sign in here with the account the link is for.";
    alert.textContent = valid && !ready && justSignedIn ? "You signed in with a different account. Try the account this link is for." : "";
    return ready;
  } catch (error) {
    button.hidden = true;
    help.textContent = "Could not check the link. Open the original link again.";
    alert.textContent = error.message;
  }
}

if (addition) {
  const template = document.querySelector("#addition-login");
  template.replaceWith(template.content);
  const login = document.querySelector("#login");
  const existing = document.querySelector("#existing");
  existing.onclick = () => run("login", existing);
  login.onsubmit = event => {
    event.preventDefault();
    const fields = Object.fromEntries(new FormData(login));
    login.elements.password.value = "";
    run("password", event.submitter || login.querySelector("button"), fields);
  };
  checkAddition();
  window.addEventListener("focus", () => {
    if (!document.querySelector("#sign-in").hidden && !existing.disabled) checkAddition();
  });
}

button.onclick = () => run(purpose, button, {token});
document.addEventListener("submit", event => {
  if (event.target.id !== "passkey-signup") return;
  event.preventDefault();
  run("signup", event.submitter, {name: event.target.elements.name.value});
});
if (accountPage && !token) {
  const password = document.querySelector("#password");
  const proof = () => {
    const value = password.value;
    password.value = "";
    return {password: value};
  };
  post({purpose: "account"}).then(account => {
    document.querySelector("#account").hidden = false;
    document.querySelector("#account-name").textContent = account.name;
    const useExisting = account.personal;
    const passwordLabel = document.querySelector("#password-label");
    passwordLabel.hidden = useExisting || account.fresh;
    button.hidden = !useExisting;
    help.textContent = account.fresh
      ? "Confirm on your device to add a passkey. If more than five minutes have passed, sign in again."
      : account.personal ? "Sign in again with a passkey before making changes."
      : "Enter your app password or sign in again with Google or a passkey.";
    const register = document.querySelector("#register");
    register.hidden = useExisting;
    register.onclick = () => run("register", register, proof());
    if (useExisting) help.textContent = "Use an existing passkey to add another. To remove a key, sign in again within five minutes.";
    const localKeys = account.keys.filter(key => key.rp === location.hostname);
    const reauth = document.querySelector("#reauth");
    reauth.hidden = account.fresh || !localKeys.length;
    reauth.onclick = () => run("login", reauth);
    for (const key of account.keys) {
      const row = document.createElement("li");
      row.textContent = key.rp + " · " + new Date(key.created * 1000).toLocaleString() + " ";
      const last = !localKeys.some(other => other.id !== key.id);
      if (account.canRemoveLast || !last) {
        const remove = document.createElement("button");
        remove.type = "button";
        remove.textContent = "Remove passkey";
        remove.disabled = useExisting && !account.fresh;
        remove.onclick = () => {
          if (last && account.removeLastNeedsPassword && !password.value) {
            passwordLabel.hidden = false;
            alert.textContent = "Enter your app password to remove your last passkey.";
            password.focus();
            return;
          }
          if (confirm("Remove this passkey and sign out on all devices?")) {
            run("remove", remove, {...proof(), key: key.id});
          }
        };
        row.append(remove);
      }
      document.querySelector("#keys").append(row);
    }
  }).catch(() => {
    const signIn = document.createElement("a");
    signIn.href = "/_konae/login";
    signIn.textContent = "Sign in";
    help.replaceChildren(signIn, " with your own account to manage passkeys. If you have no sign-in method yet, ask the owner for a first passkey link.");
  });
}
}
