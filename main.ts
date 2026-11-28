// PNG Squeeze entry: re-encode every screenshot in /input/<id>/image.png as
// the smallest lossless PNG the encoder finds, writing /output/<id>/image.png.
// Node 22 runs node /bot/main.ts; outside a container MAKEFUN_INPUT_DIR and
// MAKEFUN_OUTPUT_DIR stand in for /input and /output. One image at a time,
// deterministic: the same input bytes always write the same output bytes.
//
// The final DEFLATE stage is the Rust optimal-parse encoder, compiled to
// wasm32 and embedded as base64 in wasm.mjs (built from src/*.rs; see
// wasm.mjs for the build record). main.ts instantiates it once, writes each
// image's filtered scanline bytes into the module's linear memory, calls
// deflate_zlib, and reads the zlib stream back. The stream is trusted only
// when it inflates back to exactly the filtered bytes it was made from;
// anything off — a failed instantiation, a failed allocation, a zero-length
// stream, a stream that does not inflate back — falls back to the JS
// encoder in squeeze.mjs, which answers every image itself. The entry
// always answers. Per image the WASM stream and the JS level-9 streams are
// both tried and the smallest kept, so the WASM encoder only ever helps,
// never hurts: an image where it loses keeps the JS stream.
import { mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { inflateSync } from 'node:zlib';
import { WASM_BASE64 } from './wasm.mjs';

/** The encoder, imported by its URL (a .mjs module carries no types) and typed by its contract. */
const { decodePng, encodePngWith } = (await import(new URL('./squeeze.mjs', import.meta.url).href)) as {
  decodePng: (bytes: Uint8Array) => { width: number; height: number; rgba: Uint8Array };
  encodePngWith: (
    rgba: Uint8Array,
    width: number,
    height: number,
    deflateExtra: ((data: Uint8Array) => Uint8Array | null) | null,
  ) => Uint8Array;
};

/** The WASM module's exports once instantiated, or null when it could not be. */
let wasm: {
  memory: WebAssembly.Memory;
  alloc: (n: number) => number;
  deflate_zlib: (inPtr: number, inLen: number) => number;
  out_ptr: () => number;
  out_len: () => number;
} | null = null;
try {
  const { instance } = await WebAssembly.instantiate(Buffer.from(WASM_BASE64, 'base64'), {});
  wasm = instance.exports as typeof wasm;
} catch {
  wasm = null;
}

/**
 * The WASM DEFLATE of `data` (an image's filtered scanline bytes): the
 * validated zlib stream, or null when the WASM encoder cannot answer.
 * The stream is trusted only when it inflates back to exactly `data`;
 * a fresh copy is returned, since the module's memory may grow (and detach
 * a view) on a later allocation.
 */
function wasmDeflate(data: Uint8Array): Uint8Array | null {
  const w = wasm;
  if (w === null) return null;
  try {
    const ptr = w.alloc(data.length);
    if (!ptr) return null;
    // Fresh view: the buffer may have grown (and detached) on alloc.
    new Uint8Array(w.memory.buffer, ptr, data.length).set(data);
    const len = w.deflate_zlib(ptr, data.length);
    if (len === 0) return null;
    const outPtr = w.out_ptr();
    const outLen = w.out_len();
    if (outLen !== len || outLen === 0) return null;
    // Fresh view again (the encoder may have grown the memory), copy out.
    const stream = new Uint8Array(w.memory.buffer, outPtr, outLen).slice();
    const back = inflateSync(stream);
    if (back.length !== data.length) return null;
    for (let i = 0; i < data.length; i++) if (back[i] !== data[i]) return null;
    return stream;
  } catch {
    return null;
  }
}

const I = process.env.MAKEFUN_INPUT_DIR ?? '/input';
const O = process.env.MAKEFUN_OUTPUT_DIR ?? '/output';
for (const id of readdirSync(I).sort()) {
  const input = new Uint8Array(readFileSync(join(I, id, 'image.png')));
  mkdirSync(join(O, id), { recursive: true });
  const outPath = join(O, id, 'image.png');
  try {
    const image = decodePng(input);
    writeFileSync(outPath, encodePngWith(image.rgba, image.width, image.height, wasmDeflate));
  } catch (err) {
    // Never leave an instance unanswered: the stored input PNG is itself a
    // legal answer (colour type 6, unfiltered, one zlib stream), so write it
    // back unchanged and keep going with the rest of the set.
    console.error(`png-squeeze: ${id}: encoder failed (${err}), writing input back`);
    writeFileSync(outPath, input);
  }
}
