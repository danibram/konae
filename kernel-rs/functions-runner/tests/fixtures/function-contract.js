const initializedAt = Date.now();
const timeout = AbortSignal.timeout;

export function handle(request) {
  switch (new URL(request.url).pathname) {
    case '/fetch':
      try { fetch('https://example.invalid'); } catch {}
      return new Response('unexpected success');
    case '/timeout':
      try { timeout(1); } catch {}
      return new Response('unexpected success');
    case '/invalid-response':
      return { status: 200, headers: new Headers(), body: null };
    case '/headers-methods': {
      const url = request.url;
      const source = new Headers({ 'X-B': '1' });
      const json = Response.json({ a: 1 }, { headers: source });
      source.set('X-B', '2');
      const controller = new AbortController();
      const withSignal = new Request(url, { signal: controller.signal });
      const cloned = withSignal.clone();
      controller.abort();
      const throws = (run) => {
        try { run(); return false; } catch (error) { return error instanceof TypeError; }
      };
      let getBody = false;
      try { new Request(url, { method: 'GET', body: 'x' }); }
      catch (error) { getBody = error instanceof TypeError; }
      return Response.json({
        get: new Request(url, { method: 'get' }).method === 'GET',
        patch: new Request(url, { method: 'patch' }).method === 'patch',
        post: new Request(url, { method: 'Post' }).method === 'POST',
        getBody,
        header: new Headers([['X-A', ' v \t']]).get('x-a') === 'v',
        emptyName: throws(() => new Headers({ '': 'x' })),
        spaceName: throws(() => new Headers({ 'a b': 'x' })),
        nonAscii: throws(() => new Headers({ é: 'x' })),
        cr: throws(() => new Headers({ a: 'x\ry' })),
        lf: throws(() => new Headers({ a: 'x\ny' })),
        nul: throws(() => new Headers({ a: 'x\0' })),
        signal: request.signal instanceof AbortSignal,
        cloneAborted: cloned.signal.aborted === true && withSignal.signal.aborted === true,
        contentType: json.headers.get('content-type') === 'application/json',
        copied: json.headers.get('x-b') === '1',
      });
    }
    default: {
      const controller = new AbortController();
      controller.abort('fixture');
      return Response.json({
        initializedAt,
        fetch: typeof fetch,
        wasm: typeof WebAssembly,
        requestSignal: request.signal instanceof AbortSignal && !request.signal.aborted,
        appSignal: controller.signal.reason,
      });
    }
  }
}
