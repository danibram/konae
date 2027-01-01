
async function createPromiseClasses() {}
new DataView(new Uint8Array(1).buffer);
createPromiseClasses();

export_handle = (inputPointer, inputLength, responseLimit, outputPointer) => handle(
  TEXT_DECODER_UTF8.decode(new Uint8Array($memory.buffer, inputPointer, inputLength)),
  responseLimit >>> 0,
  output => {
    const { ptr, len } = $lowerString(output);
    const result = dataView($memory);
    result.setUint32(outputPointer, ptr, true);
    result.setUint32(outputPointer + 4, len, true);
  },
);
