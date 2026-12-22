{
const button = document.querySelector("#passkey");
const accountPage = location.pathname === "/_konae/passkeys";
const fragment = new URLSearchParams(location.hash.slice(1));
const addition = accountPage && fragment.get("add");
const token = addition || (accountPage && fragment.get("enroll"));
const purpose = token ? "register" : accountPage ? "add" : "login";
if (token) history.replaceState(null, "", location.pathname);
const host = document.querySelector("#host");
if (host) host.textContent = location.host;
if (accountPage) {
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
button.onclick = async () => {
  const alert = document.querySelector("#passkey-error");
  alert.textContent = "";
  button.disabled = true;
  try {
    let step = await post({purpose, token});
    while (step.options) {
      const credential = step.purpose === "register"
        ? await navigator.credentials.create({publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(step.options)})
        : await navigator.credentials.get({publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(step.options)});
      step = await post({purpose: step.purpose, credential: credential.toJSON()});
    }
    if (accountPage) location.replace("/");
    else location.reload();
  } catch (error) {
    alert.textContent = error.name === "NotAllowedError" ? "No passkey confirmed. Try again." : error.message;
    button.disabled = false;
  }
};
}
