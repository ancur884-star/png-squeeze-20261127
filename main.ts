// PNG Squeeze entry: re-encode every screenshot in /input/<id>/image.png as
// the smallest lossless PNG the encoder finds, writing /output/<id>/image.png.
// Node 22 runs node /bot/main.ts; outside a container MAKEFUN_INPUT_DIR and
// MAKEFUN_OUTPUT_DIR stand in for /input and /output. One image at a time,
// deterministic: the same input bytes always write the same output bytes.
import { mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

/** The encoder, imported by its URL (a .mjs module carries no types) and typed by its contract. */
const { decodePng, encodePng } = (await import(new URL('./squeeze.mjs', import.meta.url).href)) as {
  decodePng: (bytes: Uint8Array) => { width: number; height: number; rgba: Uint8Array };
  encodePng: (rgba: Uint8Array, width: number, height: number) => Uint8Array;
};

const I = process.env.MAKEFUN_INPUT_DIR ?? '/input';
const O = process.env.MAKEFUN_OUTPUT_DIR ?? '/output';
for (const id of readdirSync(I).sort()) {
  const input = new Uint8Array(readFileSync(join(I, id, 'image.png')));
  mkdirSync(join(O, id), { recursive: true });
  const outPath = join(O, id, 'image.png');
  try {
    const image = decodePng(input);
    writeFileSync(outPath, encodePng(image.rgba, image.width, image.height));
  } catch (err) {
    // Never leave an instance unanswered: the stored input PNG is itself a
    // legal answer (colour type 6, unfiltered, one zlib stream), so write it
    // back unchanged and keep going with the rest of the set.
    console.error(`png-squeeze: ${id}: encoder failed (${err}), writing input back`);
    writeFileSync(outPath, input);
  }
}
