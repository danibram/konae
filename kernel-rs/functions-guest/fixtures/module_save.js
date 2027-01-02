export async function handle(request, context) {
  if ('open' in context.files) throw new Error('Unlisted Files method');

  const text = await context.files.save('text', 'x'.repeat(21844) + '𐍈!', {
    idempotencyKey: 'text-key', type: 'text/plain', folder: 'notes', visibility: 'private',
    to: 'reports', input: { period: '2026-12' },
  });
  const bytes = new Uint8Array(64 * 1024 + 3);
  bytes[0] = 7;
  bytes[1] = 0xff;
  bytes[bytes.length - 1] = 0x80;
  await context.files.save('bytes', bytes.subarray(1), { idempotencyKey: 'bytes-key' });
  await context.files.save('stream', new ReadableStream({
    start(controller) {
      controller.enqueue(new Uint8Array([0, 0xff]));
      controller.enqueue(new Uint8Array(0));
      controller.enqueue(new Uint8Array([0x80]));
      controller.close();
    },
  }), { idempotencyKey: 'stream-key' });
  let cancelled = false;
  const bad = new ReadableStream({
    start(controller) {
      controller.enqueue(new Uint8Array([1]));
      controller.enqueue('invalid');
    },
    cancel() { cancelled = true; },
  });
  try {
    await context.files.save('bad', bad, { idempotencyKey: 'bad-key' });
    throw new Error('Accepted an invalid stream chunk');
  } catch (error) {
    if (!(error instanceof TypeError)) throw error;
  }
  if (!cancelled || bad.locked) throw new Error('Failed to release the cancelled source');

  const scan = await context.ocr.scan(text.id, { language: 'eng' });
  const missing = await context.ocr.scan('missing');
  const document = await context.documents.render('statement', { total: 17 }, {
    name: 'statement.pdf', resources: { logo: text.id },
  });
  if ('handle' in document) throw new Error('Unexpected public document handle');
  const pdf = await new Response(document.body).text();
  return Response.json({ scan, missing, pdf });
}
