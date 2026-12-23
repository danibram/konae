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
if (accountPage) {
  document.querySelector("#join")?.remove();
  button.textContent = addition ? "Add passkey" : token ? "Create passkey" : "Add another passkey";
  const help = document.querySelector("#help");
  help.textContent = addition
    ? "First sign in to this app with the matching account in this browser. Then return here to add a passkey."
    : token
    ? "Confirm on your device to open this app. Only continue if you trust the person who sent this link."
    : "Use an existing passkey first. Then choose where to save the new one.";
  if (addition) {
    const signIn = document.createElement("a");
    signIn.href = "/_konae/login";
    signIn.target = "_blank";
    signIn.rel = "noopener noreferrer";
    signIn.textContent = "Sign in to the app";
    help.append(" ", signIn);
  }
}
async function post(data) {
  const response = await fetch("/_konae/passkeys", {
    method: "POST", headers: {"content-type": "application/json"}, body: JSON.stringify(data)
  });
  const result = await response.json();
  if (!response.ok) throw Error(result.error || "Try again.");
  return result;
}
async function run(action, trigger, data) {
  const alert = document.querySelector("#passkey-error");
  alert.textContent = "";
  trigger.disabled = true;
  try {
    let step = await post({purpose: action, ...data});
    while (step.options) {
      const credential = ["register", "signup", "invite"].includes(step.purpose)
        ? await navigator.credentials.create({publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(step.options)})
        : await navigator.credentials.get({publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(step.options)});
      step = await post({purpose: step.purpose, credential: credential.toJSON()});
    }
    if (accountPage || invitation) location.replace("/");
    else location.reload();
  } catch (error) {
    alert.textContent = error.name === "NotAllowedError" ? "No passkey confirmed. Try again." : error.message;
    trigger.disabled = false;
  }
};

button.onclick = () => run(purpose, button, {token});
document.addEventListener("submit", event => {
  if (event.target.id !== "passkey-signup") return;
  event.preventDefault();
  run("signup", event.submitter, {name: event.target.elements.name.value});
});
if (accountPage && !token) {
  const help = document.querySelector("#help");
  const password = document.querySelector("#password");
  const proof = () => {
    const value = password.value;
    password.value = "";
    return {password: value};
  };
  post({purpose: "account"}).then(account => {
    document.querySelector("#account").hidden = false;
    document.querySelector("#account-name").textContent = account.name;
    document.querySelector("#password-label").hidden = account.personal || account.fresh;
    button.hidden = !account.personal;
    help.textContent = account.fresh
      ? "Confirm on your device to add a passkey. If more than five minutes have passed, sign in again."
      : account.personal ? "Sign in again with a passkey before making changes."
      : "Enter your app password or sign in again with Google or a passkey.";
    const register = document.querySelector("#register");
    register.hidden = account.personal;
    register.onclick = () => run("register", register, proof());
    if (account.personal) help.textContent = "Use an existing passkey to add another. To remove a key, sign in again within five minutes.";
    for (const key of account.keys) {
      const row = document.createElement("li");
      row.textContent = key.rp + " · " + new Date(key.created * 1000).toLocaleString() + " ";
      if (!account.personal || account.keys.length > 1) {
        const remove = document.createElement("button");
        remove.type = "button";
        remove.textContent = "Remove passkey";
        remove.disabled = account.personal && !account.fresh;
        remove.onclick = () => {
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
    help.append(" To manage keys, ", signIn, " with your own verified account. Use password recovery to verify an email address.");
  });
}
}
