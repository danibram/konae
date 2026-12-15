const initializedAt = Date.now();
const timeout = AbortSignal.timeout;

export async function handle(request) {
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
      const headers = new Headers([['X-A', 'a'], ['x-a', 'b']]);
      const entries = new Headers({ 'X-Z': ' last ', 'X-A': 'first', 'x-a': 'second' });
      const cookies = new Headers([['Set-Cookie', 'a=1'], ['set-cookie', 'b=2']]);
      const rejected = throws(() => headers.set('x-a', 'bad\nvalue'));
      const preserved = rejected && headers.get('X-A') === 'a, b';
      let conversions = 0;
      headers.set({ toString() { conversions++; return 'X-A'; } }, ' c\t');
      let getBody = false;
      try { new Request(url, { method: 'GET', body: 'x' }); }
      catch (error) { getBody = error instanceof TypeError; }
      return Response.json({
        get: new Request(url, { method: 'get' }).method === 'GET',
        patch: new Request(url, { method: 'patch' }).method === 'patch',
        post: new Request(url, { method: 'Post' }).method === 'POST',
        getBody,
        header: new Headers([['X-A', ' v \t']]).get('x-a') === 'v',
        single: [...source],
        ordered: [...entries],
        cookies: [...cookies],
        preserved,
        replaced: headers.get('x-a') === 'c' && conversions === 1,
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
    case '/body': {
      const mode = new URL(request.url).searchParams.get('mode');
      const decode = async (stream) => {
        const chunks = [];
        for await (const chunk of stream) {
          chunks.push(chunk instanceof Uint8Array ? chunk : new Uint8Array(chunk));
        }
        const bytes = new Uint8Array(chunks.reduce((size, chunk) => size + chunk.length, 0));
        let offset = 0;
        for (const chunk of chunks) {
          bytes.set(chunk, offset);
          offset += chunk.length;
        }
        return new TextDecoder().decode(bytes);
      };
      if (mode === 'json') {
        const value = await request.json();
        const body = request.body;
        let after = false;
        let locked = false;
        try {
          const read = await body.getReader().read();
          after = body != null && read.done === true && read.value === undefined;
        } catch (error) {
          locked = error instanceof TypeError;
        }
        return Response.json({
          json: value.a === 1,
          bodyUsed: request.bodyUsed === true,
          after,
          locked,
        });
      }
      if (mode === 'twice') {
        await request.json();
        let twice = false;
        try { await request.json(); }
        catch (error) { twice = error instanceof TypeError; }
        return Response.json({ twice });
      }
      if (mode === 'text') return Response.json({ text: await request.text() === 'café' });
      if (mode === 'stream') return Response.json({ stream: await decode(request.body) === 'café' });
      if (mode === 'from') return Response.json({ from: await decode(ReadableStream.from(request.body)) === 'café' });
      if (mode === 'clone') {
        const copy = request.clone();
        return Response.json({ clone: await request.text() === 'café' && await copy.text() === 'café' });
      }
      if (mode === 'cloneUsed') {
        await request.json();
        let cloneUsed = false;
        try { request.clone(); }
        catch (error) { cloneUsed = error instanceof TypeError; }
        return Response.json({ cloneUsed });
      }
      return new Response('bad mode', { status: 400 });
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
