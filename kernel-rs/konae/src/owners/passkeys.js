const supportsPasskeys = window.isSecureContext && window.PublicKeyCredential?.parseCreationOptionsFromJSON
  && PublicKeyCredential.parseRequestOptionsFromJSON && PublicKeyCredential.prototype.toJSON;
const canUsePasskeys = () => supportsPasskeys && !clerk && location.origin === passkeyOrigin;
const keysRequest = async (action, data = {}) => (await post('/_konae/owner/account-passkeys', {action, ...data})).body;
const securityForm = $('#key-form');
let countTimer;

function clearCounts() {
  clearTimeout(countTimer);
  $('#counts').hidden = true;
  $('#counts').replaceChildren();
}

function resetSecurity() {
  clearCounts();
  securityForm.reset();
  securityForm.hidden = true;
  $('#passkeys').replaceChildren();
  $('#security').hidden = true;
  $('#installation').hidden = true;
}

async function passkeyAction(button, target, action) {
  $(target).textContent = '';
  busy(button, true, 'Checking…');
  try {
    await action();
  } catch (e) {
    fail(target, e.name === 'NotAllowedError' ? Error('Passkey verification was cancelled or timed out.') : e);
  } finally {
    busy(button, false);
  }
}

async function authenticateKey(action) {
  const options = await keysRequest(action);
  const publicKey = PublicKeyCredential.parseRequestOptionsFromJSON(options);
  const credential = await navigator.credentials.get({publicKey});
  return keysRequest('verify', {credential: credential.toJSON()});
}

$('#passkey-login').onclick = event => passkeyAction(event.currentTarget, '#auth-error', async () => {
  await authenticateKey('login');
  await signedIn(await session(), true);
});

$('#show-counts').onclick = event => passkeyAction(event.currentTarget, '#counts-error', async () => {
  clearCounts();
  const who = activeOwnerId;
  const counts = await authenticateKey('dashboard');
  if (!who || who !== activeOwnerId) return;
  for (const [key, title] of Object.entries({owners:'Owners', projects:'Projects', deployments:'Deployments', databases:'App databases'})) {
    const item = document.createElement('div');
    const label = document.createElement('dt');
    const value = document.createElement('dd');
    label.textContent = title;
    value.textContent = counts[key].toLocaleString();
    item.append(label, value);
    $('#counts').append(item);
  }
  $('#counts').hidden = false;
  countTimer = setTimeout(clearCounts, 600000);
});
window.addEventListener('pagehide', clearCounts);

function editKey(key) {
  $('#key-status').textContent = '';
  $('#key-error').textContent = '';
  securityForm.reset();
  securityForm.hidden = false;
  $('#key-name').disabled = !!key;
  $('#key-label').hidden = !!key;
  $('#key-warning').hidden = !key;
  $('#key-save').textContent = key ? 'Remove ' + key.name : 'Register passkey';
  $('#key-save').classList.toggle('button-danger', !!key);
  $(key ? '#key-password' : '#key-name').focus();
  securityForm.onsubmit = event => {
    event.preventDefault();
    passkeyAction($('#key-save'), '#key-error', async () => {
      const password = $('#key-password').value;
      $('#key-password').value = '';
      if (key) {
        await keysRequest('remove', {id:key.id, password});
      } else {
        const name = $('#key-name').value.trim();
        const options = await keysRequest('register', {name, password});
        const publicKey = PublicKeyCredential.parseCreationOptionsFromJSON(options);
        const credential = await navigator.credentials.create({publicKey});
        await keysRequest('save', {credential: credential.toJSON()});
      }
      securityForm.hidden = true;
      await refreshKeys();
      $('#key-status').textContent = key ? 'Passkey removed. Other browsers have been signed out.' : 'Passkey added.';
    });
  };
}

$('#add-key').onclick = () => editKey(null);
$('#key-cancel').onclick = () => {
  securityForm.reset();
  securityForm.hidden = true;
  $('#key-error').textContent = '';
};

async function refreshKeys() {
  if (!canUsePasskeys()) return;
  const who = activeOwnerId;
  const {keys, firstKeyGrantsDashboard} = await keysRequest('list');
  if (!who || who !== activeOwnerId) return;
  clearCounts();
  $('#security').hidden = false;
  $('#add-key').disabled = keys.length >= 16;
  $('#first-owner').hidden = !firstKeyGrantsDashboard;
  $('#installation').hidden = !keys.some(key => key.dashboard);
  $('#passkeys').replaceChildren();
  for (const key of keys) {
    const item = document.createElement('li');
    const info = document.createElement('div');
    const name = document.createElement('strong');
    const reference = document.createElement('small');
    name.textContent = key.name + (key.dashboard ? ' · Installation access' : '');
    reference.textContent = 'Added ' + new Date(key.created * 1000).toLocaleDateString() + ' · ' + key.id;
    info.append(name, reference);
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.className = 'button button-sm';
    remove.textContent = 'Remove';
    remove.setAttribute('aria-label', 'Remove ' + key.name);
    remove.onclick = () => editKey(key);
    item.append(info, remove);
    $('#passkeys').append(item);
  }
}
