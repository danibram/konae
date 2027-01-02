export async function handle(request, context) {
  if (new URL(request.url).pathname === '/legacy') {
    return Response.json({ files: 'files' in context });
  }
  if (await context.files.open('missing') !== null) throw new Error('Expected null');
  const file = await context.files.open('read');
  if ('handle' in file) throw new Error('Unexpected public handle');
  const reader = file.body.getReader();
  const first = await reader.read();
  const last = await reader.read();
  const end = await reader.read();
  if (first.done || last.done || !(first.value instanceof Uint8Array) ||
      !(last.value instanceof Uint8Array) || !end.done) {
    const describe = ({ value, done }) => [Object.prototype.toString.call(value), value?.length, done];
    throw new Error(`Expected two byte chunks and EOF: ${JSON.stringify([first, last, end].map(describe))}`);
  }
  const cancelled = await context.files.open('cancel');
  await cancelled.body.cancel();
  await context.files.open('drop');
  return Response.json(await context.actions.call('verify', {
    id: file.id,
    name: file.name,
    type: file.type,
    size: file.size,
    bytes: [...first.value, ...last.value],
  }));
}
