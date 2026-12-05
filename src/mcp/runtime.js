(() => {
  const prefix = /^\/p\/([^\/]+)(\/|$)/.exec(location.pathname);
  const base = prefix ? '/p/' + prefix[1] : '';
  const endpoint = base + '/_konae/mcp';
  const functionClients = /* konae:function-clients */ {};
  let connected;

  async function rpc(method, params, notification = false) {
    const id = crypto.randomUUID();
    const response = await fetch(endpoint, {
      method: 'POST', credentials: 'same-origin',
      headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream', 'MCP-Protocol-Version': '2025-11-25' },
      body: JSON.stringify({ jsonrpc: '2.0', ...(!notification ? { id } : {}), method, ...(params ? { params } : {}) }),
    });
    if (notification && response.status === 202) return;
    const body = await response.json().catch(() => ({}));
    if (!response.ok) {
      const error = new Error(typeof body.error === 'string' ? body.error : 'Runtime MCP request failed.');
      error.status = response.status;
      throw error;
    }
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

  async function sendWhole(transferId, bytes) {
    const response = await fetch(base + '/_konae/transfers/' + encodeURIComponent(transferId), {
      method: 'PUT', credentials: 'same-origin', headers: { 'content-type': 'application/octet-stream' }, body: bytes,
    });
    const body = await response.json().catch(() => ({}));
    if (response.ok && body.result?.complete === true) return;
    const error = new Error(typeof body.error === 'string' ? body.error : 'File upload failed.');
    error.status = response.status;
    throw error;
  }

  async function sendDirect(uploadUrl, bytes) {
    let response;
    for (let attempt = 0; attempt < 2; attempt++) {
      try {
        response = await fetch(base + uploadUrl, {
          method: 'PUT', credentials: 'same-origin',
          headers: { 'content-type': 'application/octet-stream' }, body: bytes,
        });
        break;
      } catch (error) {
        if (attempt === 1) throw error;
      }
    }
    const body = await response.json().catch(() => ({}));
    if (response.ok && body.result?.id) return body.result;
    const error = new Error(typeof body.error === 'string' ? body.error : 'File upload failed.');
    error.status = response.status;
    throw error;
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
        const stored = await sendDirect(transfer.uploadUrl, bytes);
        return { ...stored, url: fileUrl(stored.id) };
      } catch (error) {
        await call('transfer_cancel', { transferId: transfer.transferId }).catch(() => {});
        throw error;
      }
    }
    try {
      await sendWhole(transfer.transferId, bytes);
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
      catch (error) { if (error.status === 401) location.assign(base + '/_konae/login'); throw error; }
    } },
    auth: {
      session: async () => {
        try { return await call('auth_session'); }
        catch (error) { if (error.status === 401) return { userId: 'anonymous', name: 'Anonymous', role: 'anonymous' }; throw error; }
      },
      signIn: async () => { await call('auth_session'); location.assign(base + '/_konae/login'); },
      signInWithGoogle: () => { location.assign(base + '/_konae/auth/google/start'); },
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
