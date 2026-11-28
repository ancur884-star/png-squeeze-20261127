// PNG Squeeze encoder — written for make.fun's png-squeeze-01-run-20261127.
// Decodes a stored RGBA screenshot, screens colour-type and per-row filter
// forms the way the contest's own scale compressor weighs them, and writes
// the smallest lossless PNG the fixed strategy finds. Everything here is
// deterministic: same input bytes always give the same output bytes, and no
// choice depends on a clock, randomness or iteration order.
//
// Strategy, in brief:
//  - colour type: a palette (type 3 + tRNS) when the image holds at most 256
//    distinct RGBA colours; grey (type 0) or grey+alpha (type 4) when every
//    pixel is grey; RGB (type 2) or RGBA (type 6) otherwise; a single fully
//    transparent value no opaque pixel uses is keyed by tRNS instead of an
//    alpha channel. Palette entries go transparent-first, then by count or
//    by luminance, and each order is screened separately.
//  - filters: every row unfiltered, one fixed filter for every row, or each
//    row its own by the minimum-sum heuristic, the fewest-distinct-pairs
//    heuristic, or brute force (each of the five filters compressed by zlib
//    after the 32 KiB written before it, the smallest kept, the lower type
//    on a tie).
//  - the screen weighs each choice by its zlib stream at level 6 plus its
//    PLTE/tRNS chunk bytes and keeps the smallest, the first on a tie.
//  - the winner is re-compressed at level 9 under a few settings and the
//    smallest stream is written, so the file never holds more than the
//    screen's own stream.

import { deflateSync, inflateSync } from 'node:zlib';

/* ------------------------------------------------------------------ */
/* PNG file pieces: signature, CRC-32, chunk writer, IHDR.            */
/* ------------------------------------------------------------------ */

const SIGNATURE = Uint8Array.of(137, 80, 78, 71, 13, 10, 26, 10);

const CRC_TABLE = (() => {
  const table = new Int32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c;
  }
  return table;
})();

/** CRC-32 (ISO 3309) of bytes[start, end). */
function crc32(bytes, start = 0, end = bytes.length) {
  let c = -1;
  for (let i = start; i < end; i++) c = CRC_TABLE[(c ^ bytes[i]) & 0xff] ^ (c >>> 8);
  return (c ^ -1) >>> 0;
}

const ascii = (s) => Uint8Array.from(s, (ch) => ch.charCodeAt(0));

/** A PNG file of `chunks`, each [type, data]: signature, then each chunk with its length and CRC. */
function pngOf(chunks) {
  let size = SIGNATURE.length;
  for (const [, data] of chunks) size += 12 + data.length;
  const out = new Uint8Array(size);
  const view = new DataView(out.buffer);
  out.set(SIGNATURE, 0);
  let at = SIGNATURE.length;
  for (const [type, data] of chunks) {
    view.setUint32(at, data.length);
    out.set(ascii(type), at + 4);
    out.set(data, at + 8);
    view.setUint32(at + 8 + data.length, crc32(out, at + 4, at + 8 + data.length));
    at += 12 + data.length;
  }
  return out;
}

/** IHDR's data: width, height, bit depth 8, the colour type, compression 0, filter 0, no interlace. */
function ihdrOf(width, height, colourType) {
  const d = new Uint8Array(13);
  const v = new DataView(d.buffer);
  v.setUint32(0, width);
  v.setUint32(4, height);
  d[8] = 8;
  d[9] = colourType;
  return d;
}

/* ------------------------------------------------------------------ */
/* PNG decoding: read a PNG into RGBA (any accepted colour type).      */
/* ------------------------------------------------------------------ */

const CHANNELS = Object.freeze({ 0: 1, 2: 3, 3: 1, 4: 2, 6: 4 });
const CHUNKS = ['IHDR', 'PLTE', 'tRNS', 'IDAT', 'IEND'];

/** The Paeth predictor of PNG's filter 4. */
function paeth(a, b, c) {
  const p = a + b - c;
  const pa = p > a ? p - a : a - p;
  const pb = p > b ? p - b : b - p;
  const pc = p > c ? p - c : c - p;
  if (pa <= pb && pa <= pc) return a;
  return pb <= pc ? b : c;
}

function fail(why) {
  throw new Error(why);
}

/**
 * The image a PNG holds, as RGBA (4 bytes a pixel, rows top to bottom), or
 * an error when it is not a PNG the contest reads. Only the chunk types the
 * contest accepts are read; every chunk's CRC must match.
 */
export function decodePng(bytes) {
  if (!(bytes instanceof Uint8Array)) fail('not bytes');
  if (bytes.length < SIGNATURE.length || SIGNATURE.some((b, i) => bytes[i] !== b)) fail('no PNG signature');
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let at = SIGNATURE.length;
  let header = null;
  let palette = null;
  let trns = null;
  const idat = [];
  let idatDone = false;
  let ended = false;
  while (at < bytes.length) {
    if (ended) fail('bytes after IEND');
    if (at + 12 > bytes.length) fail(`chunk at byte ${at} is cut short`);
    const len = view.getUint32(at);
    if (len > 0x7fffffff || at + 12 + len > bytes.length) fail(`chunk at byte ${at} claims bytes the file does not hold`);
    const type = String.fromCharCode(bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]);
    if (!/^[A-Za-z]{4}$/.test(type)) fail(`chunk at byte ${at} has no chunk type`);
    if (crc32(bytes, at + 4, at + 8 + len) !== view.getUint32(at + 8 + len)) fail(`${type} chunk at byte ${at} fails its CRC`);
    const data = bytes.subarray(at + 8, at + 8 + len);
    at += 12 + len;
    if (!CHUNKS.includes(type)) fail(`holds a ${type} chunk`);
    if (header === null && type !== 'IHDR') fail(`first chunk is ${type}, not IHDR`);
    if (type !== 'IDAT' && idat.length > 0) idatDone = true;
    if (type === 'IHDR') {
      if (header !== null) fail('IHDR twice');
      if (len !== 13) fail('IHDR is not 13 bytes');
      const dv = new DataView(data.buffer, data.byteOffset, 13);
      header = { width: dv.getUint32(0), height: dv.getUint32(4), depth: data[8], colourType: data[9], compression: data[10], filter: data[11], interlace: data[12] };
      if (header.width === 0 || header.height === 0) fail('width or height is 0');
      if (header.depth !== 8) fail(`bit depth is ${header.depth}, not 8`);
      if (!Object.hasOwn(CHANNELS, header.colourType)) fail(`colour type is ${header.colourType}`);
      if (header.compression !== 0 || header.filter !== 0) fail('compression or filter method is not 0');
      if (header.interlace !== 0) fail('interlaced');
    } else if (type === 'PLTE') {
      if (palette !== null) fail('PLTE twice');
      if (header.colourType !== 3) fail('PLTE with a colour type other than 3');
      if (idat.length > 0) fail('PLTE follows IDAT');
      if (len === 0 || len % 3 !== 0 || len > 768) fail('PLTE is not 1 to 256 entries of 3 bytes');
      palette = data;
    } else if (type === 'tRNS') {
      if (trns !== null) fail('tRNS twice');
      if (idat.length > 0) fail('tRNS follows IDAT');
      const ct = header.colourType;
      if (ct === 3) {
        if (palette === null) fail('tRNS comes before PLTE');
        if (len > palette.length / 3) fail('tRNS holds more entries than the palette');
      } else if (ct === 0 || ct === 2) {
        if (len !== (ct === 0 ? 2 : 6)) fail('tRNS is the wrong length for its colour type');
        for (let i = 0; i < len; i += 2) if (data[i] !== 0) fail('tRNS names a sample over 255');
      } else fail(`tRNS with colour type ${ct}`);
      trns = data;
    } else if (type === 'IDAT') {
      if (idatDone) fail('IDAT chunks are not in a row');
      if (header.colourType === 3 && palette === null) fail('IDAT comes before PLTE');
      idat.push(data);
    } else {
      if (len !== 0) fail('IEND is not empty');
      ended = true;
    }
  }
  if (!ended) fail('no IEND');
  if (idat.length === 0) fail('no IDAT');
  const { width, height, colourType } = header;
  const bpp = CHANNELS[colourType];
  const stride = width * bpp;
  const expected = height * (stride + 1);
  if (!Number.isSafeInteger(expected) || expected > 1 << 30) fail('image too large to read');
  let raw;
  try {
    raw = inflateSync(idat.length === 1 ? idat[0] : Buffer.concat(idat), { maxOutputLength: expected + 1 });
  } catch (err) {
    fail(`IDAT data is not one whole zlib stream (${String(err && err.message).split('\n')[0]})`);
  }
  if (raw.length !== expected) fail(`IDAT inflates to ${raw.length} bytes, not ${expected}`);

  // Unfilter in place, row by row.
  const samples = new Uint8Array(height * stride);
  for (let y = 0; y < height; y++) {
    const ft = raw[y * (stride + 1)];
    if (ft > 4) fail(`row ${y} has filter type ${ft}`);
    const src = y * (stride + 1) + 1;
    const o = y * stride;
    const p = o - stride;
    if (ft === 0) samples.set(raw.subarray(src, src + stride), o);
    else if (ft === 1) {
      for (let i = 0; i < stride; i++) samples[o + i] = raw[src + i] + (i >= bpp ? samples[o + i - bpp] : 0);
    } else if (ft === 2) {
      for (let i = 0; i < stride; i++) samples[o + i] = raw[src + i] + (y > 0 ? samples[p + i] : 0);
    } else if (ft === 3) {
      for (let i = 0; i < stride; i++) samples[o + i] = raw[src + i] + (((i >= bpp ? samples[o + i - bpp] : 0) + (y > 0 ? samples[p + i] : 0)) >> 1);
    } else {
      for (let i = 0; i < stride; i++) {
        const a = i >= bpp ? samples[o + i - bpp] : 0;
        const b = y > 0 ? samples[p + i] : 0;
        const c = y > 0 && i >= bpp ? samples[p + i - bpp] : 0;
        samples[o + i] = raw[src + i] + paeth(a, b, c);
      }
    }
  }

  // Expand to RGBA.
  const n = width * height;
  const rgba = new Uint8Array(n * 4);
  if (colourType === 6) rgba.set(samples);
  else if (colourType === 2) {
    const key = trns === null ? -1 : (trns[1] << 16) | (trns[3] << 8) | trns[5];
    for (let i = 0, s = 0, d = 0; i < n; i++, s += 3, d += 4) {
      rgba[d] = samples[s];
      rgba[d + 1] = samples[s + 1];
      rgba[d + 2] = samples[s + 2];
      rgba[d + 3] = ((samples[s] << 16) | (samples[s + 1] << 8) | samples[s + 2]) === key ? 0 : 255;
    }
  } else if (colourType === 0) {
    const key = trns === null ? -1 : trns[1];
    for (let i = 0, d = 0; i < n; i++, d += 4) {
      const g = samples[i];
      rgba[d] = rgba[d + 1] = rgba[d + 2] = g;
      rgba[d + 3] = g === key ? 0 : 255;
    }
  } else if (colourType === 4) {
    for (let i = 0, s = 0, d = 0; i < n; i++, s += 2, d += 4) {
      rgba[d] = rgba[d + 1] = rgba[d + 2] = samples[s];
      rgba[d + 3] = samples[s + 1];
    }
  } else {
    const entries = palette.length / 3;
    const lut = new Uint8Array(entries * 4);
    for (let e = 0; e < entries; e++) {
      lut[e * 4] = palette[e * 3];
      lut[e * 4 + 1] = palette[e * 3 + 1];
      lut[e * 4 + 2] = palette[e * 3 + 2];
      lut[e * 4 + 3] = trns !== null && e < trns.length ? trns[e] : 255;
    }
    for (let i = 0, d = 0; i < n; i++, d += 4) {
      const e = samples[i];
      if (e >= entries) fail(`pixel names palette entry ${e} of ${entries}`);
      rgba[d] = lut[e * 4];
      rgba[d + 1] = lut[e * 4 + 1];
      rgba[d + 2] = lut[e * 4 + 2];
      rgba[d + 3] = lut[e * 4 + 3];
    }
  }
  return { width, height, rgba };
}

/* ------------------------------------------------------------------ */
/* Image analysis: opaque, grey, colours (at most 256), tRNS key.     */
/* ------------------------------------------------------------------ */

/** The image's pixels as 32-bit words (a copy when its bytes do not start on a word boundary). */
function wordsOf(rgba) {
  const at = rgba.byteOffset % 4 === 0 ? rgba : rgba.slice();
  return new Uint32Array(at.buffer, at.byteOffset, at.length >>> 2);
}

/**
 * What the image holds: whether every pixel is opaque, whether every pixel
 * is grey, and its colours when at most 256 (null when more). A colour is
 * kept as its four bytes; the word is only a map key, never decoded, so the
 * result does not depend on the platform's byte order.
 */
function analyse(rgba) {
  const n = rgba.length >>> 2;
  const u32 = wordsOf(rgba);
  let opaque = true;
  let grey = true;
  const counts = new Map();
  let many = false;
  for (let i = 0, d = 0; i < n; i++, d += 4) {
    if (rgba[d + 3] !== 255) opaque = false;
    if (rgba[d] !== rgba[d + 1] || rgba[d] !== rgba[d + 2]) grey = false;
    if (!many) {
      const c = u32[i];
      const k = counts.get(c);
      if (k === undefined) {
        if (counts.size === 256) many = true;
        else counts.set(c, 1);
      } else counts.set(c, k + 1);
    }
  }
  let colours = null;
  if (!many) {
    colours = [];
    for (const [word, count] of counts) {
      const b = new Uint8Array(Uint32Array.of(word).buffer);
      colours.push({ r: b[0], g: b[1], b: b[2], a: b[3], word, count });
    }
  }
  return { opaque, grey, colours };
}

/**
 * The one fully transparent value (grey or RGB) the image may key by tRNS
 * instead of an alpha channel: every pixel opaque or that exact value at
 * alpha 0, and no opaque pixel of the same value. Null when there is none.
 */
function transparentKey(rgba, grey) {
  let key = -1;
  for (let d = 0; d < rgba.length; d += 4) {
    const a = rgba[d + 3];
    if (a === 255) continue;
    if (a !== 0) return null;
    const v = grey ? rgba[d] : (rgba[d] << 16) | (rgba[d + 1] << 8) | rgba[d + 2];
    if (key === -1) key = v;
    else if (key !== v) return null;
  }
  if (key === -1) return null;
  for (let d = 0; d < rgba.length; d += 4) {
    if (rgba[d + 3] !== 255) continue;
    const v = grey ? rgba[d] : (rgba[d] << 16) | (rgba[d + 1] << 8) | rgba[d + 2];
    if (v === key) return null;
  }
  return key;
}

/** The image's samples in colour type `ct` (0, 2, 4 or 6) from its RGBA. */
function samplesOf(rgba, ct) {
  const n = rgba.length >>> 2;
  if (ct === 6) return rgba;
  const ch = ct === 0 ? 1 : ct === 4 ? 2 : 3;
  const out = new Uint8Array(n * ch);
  for (let i = 0, d = 0, s = 0; i < n; i++, d += 4, s += ch) {
    if (ct === 0) out[s] = rgba[d];
    else if (ct === 4) {
      out[s] = rgba[d];
      out[s + 1] = rgba[d + 3];
    } else {
      out[s] = rgba[d];
      out[s + 1] = rgba[d + 1];
      out[s + 2] = rgba[d + 2];
    }
  }
  return out;
}

/** A palette's entries in the order a trial writes them: transparent ones first (by alpha), then by `order`. */
function paletteOrder(colours, order) {
  const lum = (c) => 299 * c.r + 587 * c.g + 114 * c.b;
  return [...colours].sort((x, y) => {
    const ta = x.a === 255 ? 1 : 0;
    const tb = y.a === 255 ? 1 : 0;
    if (ta !== tb) return ta - tb;
    if (ta === 0 && x.a !== y.a) return x.a - y.a;
    if (order === 'luminance') return lum(x) - lum(y) || x.word - y.word;
    return y.count - x.count || x.word - y.word;
  });
}

/** The palette form: {plte, trns, indices}. */
function paletteForm(rgba, colours, order) {
  const entries = paletteOrder(colours, order);
  const index = new Map(entries.map((c, i) => [c.word, i]));
  const plte = new Uint8Array(entries.length * 3);
  let transparent = 0;
  entries.forEach((c, i) => {
    plte[i * 3] = c.r;
    plte[i * 3 + 1] = c.g;
    plte[i * 3 + 2] = c.b;
    if (c.a !== 255) transparent = i + 1;
  });
  const trns = transparent === 0 ? null : Uint8Array.from(entries.slice(0, transparent), (c) => c.a);
  const n = rgba.length >>> 2;
  const u32 = wordsOf(rgba);
  const indices = new Uint8Array(n);
  for (let i = 0; i < n; i++) indices[i] = index.get(u32[i]);
  return { plte, trns, indices };
}

/* ------------------------------------------------------------------ */
/* Filters: the five PNG row filters, their costs, brute force.        */
/* ------------------------------------------------------------------ */

/**
 * Row `cur` (stride samples, bpp a pixel, `prev` the row above or null)
 * filtered by `type` into out[0, stride).
 */
function filterRow(type, cur, prev, bpp, out) {
  const n = cur.length;
  if (type === 0) {
    out.set(cur);
    return;
  }
  if (type === 1) {
    for (let i = 0; i < n; i++) out[i] = cur[i] - (i >= bpp ? cur[i - bpp] : 0);
    return;
  }
  if (type === 2) {
    if (prev === null) {
      out.set(cur);
      return;
    }
    for (let i = 0; i < n; i++) out[i] = cur[i] - prev[i];
    return;
  }
  if (type === 3) {
    for (let i = 0; i < n; i++) {
      const a = i >= bpp ? cur[i - bpp] : 0;
      const b = prev === null ? 0 : prev[i];
      out[i] = cur[i] - ((a + b) >> 1);
    }
    return;
  }
  for (let i = 0; i < n; i++) {
    const a = i >= bpp ? cur[i - bpp] : 0;
    const b = prev === null ? 0 : prev[i];
    const c = prev !== null && i >= bpp ? prev[i - bpp] : 0;
    out[i] = cur[i] - paeth(a, b, c);
  }
}

/** The sum of a filtered row's bytes read as signed (-128 to 127), absolute: the minimum-sum heuristic's cost. */
function signedSum(row) {
  let s = 0;
  for (let i = 0; i < row.length; i++) {
    const v = row[i];
    s += v < 128 ? v : 256 - v;
  }
  return s;
}

/** The fewest-distinct-pairs heuristic's cost: distinct pairs of neighbouring bytes a filtered row holds. */
function pairsOf(row, seen, stamp) {
  let n = 0;
  for (let i = 1; i < row.length; i++) {
    const pair = (row[i - 1] << 8) | row[i];
    if (seen[pair] !== stamp) {
      seen[pair] = stamp;
      n++;
    }
  }
  return n;
}

/** The zlib setting every choice is screened by. */
const SCREEN = Object.freeze({ level: 6, memLevel: 8, strategy: 0 });
/** How many bytes written before a row brute force compresses its trials after. */
const BRUTE_CONTEXT = 32768;
/** The zlib level brute force weighs a row's trials at. */
const BRUTE_LEVEL = 4;

/**
 * The raw data of an image of `samples` (height rows of width x bpp samples),
 * each row behind its filter byte, by `choice`: a filter type (0 to 4) for
 * every row, or 'minsum', 'pairs' or 'brute' (the lower type on a tie).
 * Exported for local experiments; the entry itself only uses encodePng.
 */
export function filtered(samples, width, height, bpp, choice, raw = new Uint8Array(height * (width * bpp + 1))) {
  const stride = width * bpp;
  const trial = Array.from({ length: 5 }, () => new Uint8Array(stride + 1));
  for (let t = 0; t < 5; t++) trial[t][0] = t;
  const seen = new Uint32Array(65536);
  let stamp = 0;
  for (let y = 0; y < height; y++) {
    const cur = samples.subarray(y * stride, (y + 1) * stride);
    const prev = y === 0 ? null : samples.subarray((y - 1) * stride, y * stride);
    const at = y * (stride + 1);
    if (typeof choice === 'number') {
      raw[at] = choice;
      filterRow(choice, cur, prev, bpp, raw.subarray(at + 1, at + 1 + stride));
      continue;
    }
    const before = raw.subarray(Math.max(0, at - BRUTE_CONTEXT), at);
    let type = 0;
    let best = Infinity;
    for (let t = 0; t < 5; t++) {
      filterRow(t, cur, prev, bpp, trial[t].subarray(1));
      let cost;
      if (choice === 'minsum') cost = signedSum(trial[t].subarray(1));
      else if (choice === 'pairs') cost = pairsOf(trial[t].subarray(1), seen, ++stamp);
      else cost = deflateSync(trial[t], before.length === 0 ? { level: BRUTE_LEVEL, memLevel: 9 } : { level: BRUTE_LEVEL, memLevel: 9, dictionary: before }).length;
      if (cost < best) {
        best = cost;
        type = t;
      }
    }
    raw.set(trial[type], at);
  }
  return raw;
}

/* ------------------------------------------------------------------ */
/* Forms and the screen: which colour type and filters to try.         */
/* ------------------------------------------------------------------ */

/** The filter choices each form is screened with. */
const FILTERS = Object.freeze({
  palette: Object.freeze([0]),
  paletteByLuminance: Object.freeze([0, 'minsum', 'brute']),
  channels: Object.freeze([0, 1, 2, 4, 'minsum', 'pairs', 'brute']),
});

/** The forms to screen for an image: each {colourType, bpp, samples, plte, trns, filters}. Exported for local experiments. */
export function formsOf(rgba) {
  const { opaque, grey, colours } = analyse(rgba);
  const forms = [];
  if (colours !== null) {
    for (const [order, filters] of [
      ['count', FILTERS.palette],
      ['luminance', FILTERS.paletteByLuminance],
    ]) {
      const p = paletteForm(rgba, colours, order);
      forms.push({ colourType: 3, bpp: 1, samples: p.indices, plte: p.plte, trns: p.trns, filters });
    }
    if (!grey) return forms;
  }
  const key = opaque ? null : transparentKey(rgba, grey);
  let ct;
  let trns = null;
  if (grey) {
    ct = opaque || key !== null ? 0 : 4;
    if (key !== null) trns = Uint8Array.of(0, key);
  } else {
    ct = opaque || key !== null ? 2 : 6;
    if (key !== null) trns = Uint8Array.of(0, key >>> 16, 0, (key >>> 8) & 0xff, 0, key & 0xff);
  }
  const bpp = { 0: 1, 2: 3, 4: 2, 6: 4 }[ct];
  forms.push({ colourType: ct, bpp, samples: samplesOf(rgba, ct), plte: null, trns, filters: FILTERS.channels });
  return forms;
}

/** The bytes a form's PLTE and tRNS chunks take in its file (each 12 bytes of length, type and CRC around its data). */
const chunkBytes = (form) => (form.plte === null ? 0 : 12 + form.plte.length) + (form.trns === null ? 0 : 12 + form.trns.length);

/**
 * The screen's winner for an image: its form, filter choice and filtered
 * data, zlib's stream of it at SCREEN and its weight (that stream's bytes
 * plus its form's PLTE and tRNS chunks); the first on a tie. A loser's
 * buffer is reused by a later choice of its size. `log`, when given, takes
 * one row per screened choice {colourType, choice, bytes}.
 */
function screen(rgba, width, height, log = null) {
  let best = null;
  let spare = null;
  for (const form of formsOf(rgba)) {
    const size = height * (width * form.bpp + 1);
    const chunks = chunkBytes(form);
    for (const choice of form.filters) {
      const data = filtered(form.samples, width, height, form.bpp, choice, spare !== null && spare.length === size ? spare : new Uint8Array(size));
      spare = null;
      const zlib = deflateSync(data, SCREEN);
      const bytes = zlib.length + chunks;
      if (log !== null) log.push({ colourType: form.colourType, choice: String(choice), bytes });
      if (best === null || bytes < best.bytes) {
        if (best !== null) spare = best.data;
        best = { form, choice, data, zlib: new Uint8Array(zlib.buffer, zlib.byteOffset, zlib.length), bytes };
      } else spare = data;
    }
  }
  return best;
}

/* ------------------------------------------------------------------ */
/* Final deflate: re-compress the winner at level 9 under a few       */
/* settings and keep the smallest stream (never larger than the        */
/* screen's own stream).                                               */
/* ------------------------------------------------------------------ */

const FINAL_SETTINGS = Object.freeze([
  { level: 9, memLevel: 9, strategy: 0 },
  { level: 9, memLevel: 8, strategy: 0 },
  { level: 9, memLevel: 9, strategy: 1 },
]);

/** The PNG of an image of `form` whose IDAT holds the zlib stream `idat`. */
function pngOfForm(width, height, form, idat) {
  const chunks = [['IHDR', ihdrOf(width, height, form.colourType)]];
  if (form.plte !== null) chunks.push(['PLTE', form.plte]);
  if (form.trns !== null) chunks.push(['tRNS', form.trns]);
  chunks.push(['IDAT', idat]);
  chunks.push(['IEND', new Uint8Array(0)]);
  return pngOf(chunks);
}

/**
 * The smallest lossless PNG of the image: screen the forms, then write the
 * winner with the smallest of its level-9 streams (or the screen's own
 * level-6 stream when no level-9 stream beats it). With
 * PNG_SQUEEZE_DEBUG=1, the screen rows, the winning form and filter, and
 * each final stream's size are printed to stderr; the printed lines never
 * change the bytes written.
 */
export function encodePng(rgba, width, height) {
  return encodePngWith(rgba, width, height, null);
}

/** True when `stream` inflates to exactly `data`: a validated zlib stream of it. */
function inflatesTo(stream, data) {
  let back;
  try {
    back = inflateSync(stream);
  } catch {
    return false;
  }
  if (back.length !== data.length) return false;
  for (let i = 0; i < data.length; i++) if (back[i] !== data[i]) return false;
  return true;
}

/**
 * Like encodePng, but `deflateExtra` (when given) is one more compressor to
 * try on the winner's filtered bytes: a function (data) => Uint8Array, or
 * null when it cannot answer. Its stream is used only when it inflates
 * back to exactly the winner's filtered bytes and is smaller than the best
 * JS stream, so a bad extra compressor can never corrupt an answer. The
 * entry passes the WASM optimal-parse encoder here; the JS level-9 streams
 * stay as the fallback, so the entry always answers.
 */
export function encodePngWith(rgba, width, height, deflateExtra) {
  const debug = process.env.PNG_SQUEEZE_DEBUG === '1';
  const log = debug ? [] : null;
  const t0 = debug ? performance.now() : 0;
  const winner = screen(rgba, width, height, log);
  const t1 = debug ? performance.now() : 0;
  let idat = winner.zlib;
  let idatSettings = 'screen level 6';
  const finals = [];
  for (const settings of FINAL_SETTINGS) {
    const stream = deflateSync(winner.data, settings);
    finals.push({ settings: `level ${settings.level} memLevel ${settings.memLevel} strategy ${settings.strategy}`, bytes: stream.length });
    if (stream.length < idat.length) {
      idat = new Uint8Array(stream.buffer, stream.byteOffset, stream.length);
      idatSettings = finals[finals.length - 1].settings;
    }
  }
  let extraBytes = null;
  if (deflateExtra !== null && deflateExtra !== undefined) {
    let stream = null;
    try {
      stream = deflateExtra(winner.data);
    } catch {
      stream = null;
    }
    if (stream !== null && stream !== undefined) {
      extraBytes = stream.length;
      if (stream.length < idat.length && inflatesTo(stream, winner.data)) {
        idat = new Uint8Array(stream.buffer, stream.byteOffset, stream.length);
        idatSettings = 'extra deflate';
      }
    }
  }
  if (debug) {
    console.error(`[squeeze] screen ${Math.round(t1 - t0)}ms final ${Math.round(performance.now() - t1)}ms winner ct=${winner.form.colourType} choice=${String(winner.choice)} screenBytes=${winner.bytes} final=${idat.length} (${idatSettings})${extraBytes === null ? '' : ` extra=${extraBytes}`}`);
    for (const row of log) console.error(`[squeeze]   ct=${row.colourType} choice=${row.choice} bytes=${row.bytes}`);
    for (const f of finals) console.error(`[squeeze]   final ${f.settings}: ${f.bytes}`);
  }
  return pngOfForm(width, height, winner.form, idat);
}
