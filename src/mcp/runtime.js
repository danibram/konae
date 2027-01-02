(() => {
  const prefix = /^\/p\/([^\/]+)(\/|$)/.exec(location.pathname);
  const base = prefix ? '/p/' + prefix[1] : '';
  const endpoint = base + '/_konae/mcp';
  const functionClients = /* konae:function-clients */ {};
  let connected;

  function responseError(response, body, fallback) {
    const error = new Error(typeof body.error === 'string' ? body.error : fallback);
    error.status = response.status;
    return error;
  }

  async function rpc(method, params, notification = false) {
    const id = crypto.randomUUID();
    const response = await fetch(endpoint, {
      method: 'POST', credentials: 'same-origin',
      headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream', 'MCP-Protocol-Version': '2025-11-25' },
      body: JSON.stringify({ jsonrpc: '2.0', ...(!notification ? { id } : {}), method, ...(params ? { params } : {}) }),
    });
    if (notification && response.status === 202) return;
    const body = await response.json().catch(() => ({}));
    if (!response.ok) throw responseError(response, body, 'Runtime MCP request failed.');
    if (body.jsonrpc !== '2.0' || body.id !== id) throw Error('Invalid MCP response.');
    if (body.error) throw Error(body.error.message);
    return body.result;
  }

  async function call(name, args = {}) {
    if (!connected) connected = (async () => {
      await rpc('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'konae-app', version: '0.1.0' } });
      await rpc('notifications/initialized', undefined, true);
    })().catch(error => { connected = undefined; throw error; });
    await connected;
    const result = await rpc('tools/call', { name, arguments: args });
    if (result.isError) {
      const error = new Error(result.content?.[0]?.text || 'Runtime tool failed.');
      if (error.message === 'authentication-required') error.status = 401;
      throw error;
    }
    return result.structuredContent.result;
  }

  async function checksum(bytes) {
    return Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', bytes)), byte => byte.toString(16).padStart(2, '0')).join('');
  }

  function fileId(id) {
    if (typeof id !== 'string' || !id) throw Error('A file ID is required.');
    return id;
  }

  function visibility(value) {
    if (value !== 'private' && value !== 'public' && value !== 'app-users') throw Error('File visibility must be private or public.');
    return value;
  }

  function fileUrl(id) {
    return base + '/_konae/files/' + encodeURIComponent(fileId(id));
  }

  async function putFileBytes(path, bytes, { direct = false } = {}) {
    const attempts = direct ? 2 : 1;
    let response;
    for (let attempt = 1; attempt <= attempts; attempt++) {
      try {
        response = await fetch(base + path, {
          method: 'PUT', credentials: 'same-origin',
          headers: { 'content-type': 'application/octet-stream' }, body: bytes,
        });
        break;
      } catch (error) {
        if (attempt === attempts) throw error;
      }
    }
    const body = await response.json().catch(() => ({}));
    if (response.ok && (direct ? body.result?.id : body.result?.complete === true)) return body.result;
    throw responseError(response, body, 'File upload failed.');
  }

  async function upload(file, options) {
    const chosen = options?.visibility === undefined ? undefined : visibility(options.visibility);
    const bytes = new Uint8Array(await file.arrayBuffer());
    const metadata = {
      name: file.name ?? 'file',
      type: file.type || 'application/octet-stream',
      visibility: chosen,
      folder: options?.folder,
    };
    const transfer = await call('transfer_begin', {
      size: bytes.length, sha256: await checksum(bytes), ...metadata,
    });
    if (transfer.uploadUrl) {
      try {
        const stored = await putFileBytes(transfer.uploadUrl, bytes, { direct: true });
        return { ...stored, url: fileUrl(stored.id) };
      } catch (error) {
        await call('transfer_cancel', { transferId: transfer.transferId }).catch(() => {});
        throw error;
      }
    }
    try {
      await putFileBytes('/_konae/transfers/' + encodeURIComponent(transfer.transferId), bytes);
      const stored = await call('files_upload', { transferId: transfer.transferId, ...metadata });
      return { ...stored, url: fileUrl(stored.id) };
    } finally { await call('transfer_cancel', { transferId: transfer.transferId }).catch(() => {}); }
  }

  function matchesFields(value, fields) {
    return value !== null && typeof value === 'object' && !Array.isArray(value) &&
      Object.keys(value).length === Object.keys(fields).length &&
      Object.entries(fields).every(([name, type]) => Object.hasOwn(value, name) &&
        typeof value[name] === type && (type !== 'number' || Number.isFinite(value[name])));
  }

  async function callFunction(name, input, options) {
    if (!Object.hasOwn(functionClients, name)) throw Error(`Function ${name} has no browser client contract.`);
    const contract = functionClients[name];
    if (!matchesFields(input, contract.input)) {
      throw Object.assign(Error(`Input does not match the client contract for Function ${name}.`), {
        code: 'function.client-input',
      });
    }
    const fields = Object.fromEntries(Object.keys(contract.input).map(key => [key, input[key]]));
    const post = contract.method === 'POST';
    const query = post ? '' : new URLSearchParams(Object.entries(fields)).toString();
    const response = await fetch(base + contract.mount + (query ? '?' + query : ''), {
      method: contract.method,
      credentials: 'same-origin',
      redirect: 'error',
      headers: {
        accept: 'application/json',
        ...(post && { 'content-type': 'application/json' }),
        ...(post && options?.idempotencyKey !== undefined && { 'idempotency-key': options.idempotencyKey }),
      },
      ...(post && { body: JSON.stringify(fields) }),
    });
    const status = response.status;
    if (!response.ok) {
      const problem = await response.json().catch(() => undefined);
      const message = [problem?.error, problem?.message].find(value => typeof value === 'string');
      throw Object.assign(Error(message ?? `Function ${name} returned HTTP ${status}.`), {
        status,
        ...(typeof problem?.code === 'string' && { code: problem.code }),
      });
    }
    const mismatch = () => Object.assign(Error(`HTTP ${status} does not match the response contract for Function ${name}.`), {
      status, code: 'function.response-mismatch',
    });
    if (!Object.hasOwn(contract.responses, status)) throw mismatch();
    const shape = contract.responses[status];
    if (shape === null) {
      if (await response.text().catch(() => undefined) !== '') throw mismatch();
      return { status };
    }
    const contentType = response.headers.get('content-type')?.split(';')[0].trim().toLowerCase();
    if (contentType !== 'application/json') throw mismatch();
    const data = await response.json().catch(() => undefined);
    if (!matchesFields(data, shape)) throw mismatch();
    return { status, data };
  }

  async function account(path, input) {
    const response = await fetch(base + path, {
      method: input ? 'POST' : 'GET', credentials: 'same-origin',
      ...(input && { headers: { 'content-type': 'application/json' }, body: JSON.stringify(input) }),
    });
    const body = await response.json().catch(() => ({}));
    if (!response.ok) throw responseError(response, body, 'The account request failed.');
    return body.result ?? body;
  }

  async function session() {
    try { return await call('auth_session'); }
    catch (error) { if (error.status === 401) return { userId: 'anonymous', name: 'Anonymous', role: 'anonymous' }; throw error; }
  }

  function entered() {
    connected = undefined;
    return session();
  }

  async function passkey(purpose, input = {}) {
    let step = await account('/_konae/passkeys', { ...input, purpose });
    while (step.options) {
      const create = step.purpose !== 'login';
      let credential;
      try {
        const key = create
          ? await navigator.credentials.create({ publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(step.options) })
          : await navigator.credentials.get({ publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(step.options) });
        credential = key.toJSON();
      } catch (cause) {
        if (cause?.name === 'NotAllowedError') {
          throw Object.assign(Error('No passkey confirmed. Try again.', { cause }), { code: 'passkey.unconfirmed' });
        }
        throw Object.assign(Error('The device could not complete the passkey request. Try again.', { cause }), { code: 'passkey.device' });
      }
      step = await account('/_konae/passkeys', { purpose: step.purpose, credential });
    }
    return entered();
  }

  function accessScreen() {
    return /^\/auth\/(sign-in|invitation|password)(\.html)?$/.exec(location.pathname.slice(base.length))?.[1];
  }

  let emailLink;
  function openedLink() {
    if (emailLink) return emailLink;
    if (!['invitation', 'password'].includes(accessScreen())) return null;
    const fragment = new URLSearchParams(location.hash.slice(1));
    const purpose = ['invitation', 'verification', 'recovery'].find(name => fragment.get(name));
    if (!purpose) return null;
    emailLink = { purpose, token: fragment.get(purpose) };
    history.replaceState(history.state, '', location.pathname + location.search);
    return emailLink;
  }

  function askedPage() {
    return new URLSearchParams(location.search).get('returnTo') || '/';
  }

  // An access screen is not a page to return to. The sign-in screen names itself so the Kernel shows its own page.
  // The browser carries the fragment through the sign-in page. Google drops it, so only a client route is sent.
  function signInAddress(path, returnTo) {
    const page = location.pathname.slice(base.length) || '/';
    const screen = accessScreen();
    const here = screen && !(screen === 'sign-in' && path === '/_konae/login') ? askedPage()
      : page + location.search;
    const google = path !== '/_konae/login';
    if (returnTo !== undefined && screen === 'sign-in' && !google) returnTo = page.split('?')[0] + '?returnTo=' + encodeURIComponent(returnTo);
    const fragment = returnTo === undefined && !openedLink() && !here.includes('#') ? location.hash : '';
    const route = google && fragment.startsWith('#/') ? fragment : '';
    return base + path + '?returnTo=' + encodeURIComponent((returnTo ?? here) + route) + (google ? '' : fragment);
  }

  window.miniapp = {
    functions: { call: callFunction },
    page: {
      get params() {
        const value = typeof document === 'undefined' ? undefined : document.querySelector?.('meta[name="konae-page-params"]')?.getAttribute("content");
        if (!value) return {};
        try {
          const parsed = JSON.parse(value);
          return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {};
        } catch { return {}; }
      },
      url: path => {
        if (typeof path !== 'string' || !path.startsWith('/') || path.startsWith('//') || /[\\\u0000-\u001f\u007f]/.test(path)) throw Error('An app page path must start with one slash.');
        return base + path;
      }
    },
    actions: { call: async (name, input = {}) => {
      try { return await call('actions_invoke', { name, input }); }
      catch (error) { if (error.status === 401) location.assign(signInAddress('/_konae/login')); throw error; }
    } },
    auth: {
      session,
      options: () => account('/_konae/auth/options'),
      signIn: async (options) => {
        try { await call('auth_session'); }
        catch (error) { if (error.status !== 401) throw error; }
        location.assign(signInAddress('/_konae/login', options?.returnTo));
      },
      signInWithPassword: async ({ email, password }) => {
        await account('/_konae/auth/login', { email, password });
        return entered();
      },
      signInWithPasskey: () => passkey('login'),
      managePasskeys: () => { location.assign(base + '/_konae/passkeys'); },
      signInWithGoogle: (options) => { location.assign(signInAddress('/_konae/auth/google/start', options?.returnTo)); },
      signUp: async ({ email, password }) => {
        const answer = await account('/_konae/auth/signup', { email, password });
        return answer.status === 'link-sent' ? answer : { status: 'signed-in', session: await entered() };
      },
      signUpWithPasskey: ({ name }) => passkey('signup', { name }),
      requestPasswordReset: ({ email }) => account('/_konae/auth/recover', { email }),
      readLink: async () => {
        const link = openedLink();
        if (link?.purpose !== 'invitation') return link && { purpose: link.purpose };
        return { ...await account('/_konae/auth/invitation', { token: link.token }), purpose: link.purpose };
      },
      completeLink: async ({ method = 'password', password } = {}) => {
        const link = openedLink();
        if (!link) throw Error('This page needs the link from the email.');
        const { purpose, token } = link;
        if (method !== 'password' && purpose !== 'invitation') throw Error('This link needs a password.');
        if (method === 'google') {
          location.assign((await account('/_konae/auth/google/start', { invitation: token })).location);
          return;
        }
        if (method !== 'password' && method !== 'passkey') throw Error('Name the method password, passkey or google.');
        const signedIn = method === 'passkey' ? await passkey('invite', { token }) : await account({
          invitation: '/_konae/auth/accept', verification: '/_konae/auth/verify', recovery: '/_konae/auth/reset',
        }[purpose], { token, password }).then(entered);
        emailLink = undefined;
        return signedIn;
      },
      continueToApp: async () => {
        if ((await session()).role === 'anonymous') throw Error('Sign in before continuing to the app.');
        location.assign(base + '/_konae/login?returnTo=' + encodeURIComponent(askedPage()) + (openedLink() ? '' : location.hash));
      },
      signOut: async () => {
        const result = await call('auth_logout');
        connected = undefined;
        return result;
      },
    },
    files: {
      list: async (options) => {
        const result = [];
        for (const file of await call('files_list', { folder: options?.folder })) result.push({ ...file, url: fileUrl(file.id) });
        return result;
      },
      upload,
      url: async (id) => fileUrl(id),
      update: async (id, options) => call('files_update', { fileId: fileId(id), visibility: visibility(options && options.visibility) }),
      delete: async (id) => call('files_delete', { fileId: fileId(id) }),
    },
  };
})();
