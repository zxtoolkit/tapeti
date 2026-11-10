// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

// Generates the test tapes in core/tests/samples/ from scratch, using the app's own
// TZX writer. Nothing in them is copied from a real tape: the BASIC program, the
// screen, the machine code and the loader timings are all made up here, so the
// tapes can be redistributed under the project licence. They are fixtures for the
// tests and the smoke test, not demos: the recording and CSW blocks hold a toy
// signal, and nothing here has been shown to load in an emulator.
//
//   node scripts/make-samples.mjs
//
// Produces:
//   Tapeti demo.tzx                every block type the editor can create, in one tape
//   Tapeti demo (variant).tzx      a variation of the same program for the compare modes
//   Tapeti demo.tap                the TAP export of the demo tape
//   Tapeti demo (SpeedLock 2).tzx  a SpeedLock 2 tape in the form Taper writes one: a clicking
//                                  train, a marker, pure data, sub-blocks behind mid-syncs
//   Tapeti demo (SpeedLock 7).tzx  a SpeedLock 7 tape in the same form: a lead-in and its tones
//                                  behind a sync pair, at 2,450 / 1,225 Hz, the keys in the group name
//   Tapeti demo (second side).tzx  a tape's second side: turbo blocks at timings a little off any
//                                  loader's nominals, with no BASIC loader in front to name the loader
//   Tapeti demo (BleepLoad).tzx    a BleepLoad tape: a loader block carrying the texts and the length
//                                  code, group 1 as a chain of sub-blocks, a tone, group 2
//   Tapeti demo (ZetaLoad).tzx     a ZetaLoad tape: a BASIC block carrying the text, Block 1 with the
//                                  call and the table, Block 2 with two stretches and its check byte,
//                                  then a block of the game's own behind the ROM's pilot
//   Tapeti demo (Softlock).tzx     a Softlock tape: a BASIC block carrying the text and the numbers,
//                                  then one stream behind one pilot: the first block with the walk,
//                                  and sub-blocks through each tail to the title's load
//   Tapeti demo (Biturbo).tzx      a Biturbo tape: two parts, each a ROM header, a part header whose code
//                                  loads the blocks behind it (type 2, then type 3 in the counter form),
//                                  and a block of the menu's at 760 / 1,516 T behind them
//   Tapeti demo (Dinaload).tzx     a Dinaload tape: a BASIC block, a loader block carrying the routine and
//                                  the getter that name it, two groups of a dozen 131-byte sub-blocks, then
//                                  a Poliload loader block and a group of a dozen 36-byte sub-blocks
//   Tapeti demo (Edge).tzx         an Edge tape: a BASIC loader carrying the routine and its table of two
//                                  entries, a screen and a game at 550 / 1,100 T behind 250 half-waves,
//                                  then a block the game loads through the ROM
//   Tapeti demo (G.B. Max).tzx     a G.B. Max tape: a BASIC loader whose REM carries the routine, a screen
//                                  and a game at 566 / 1,133 T under flag 0x00, then a block the ROM reads
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

// vite is the web app's, installed in web/node_modules, which a script here does not see.
const fromWeb = createRequire(import.meta.resolve('../web/package.json'));
const { createServer } = await import(pathToFileURL(fromWeb.resolve('vite')).href);

const OUT = path.resolve('core/tests/samples');
const vite = await createServer({ configFile: 'web/vite.config.ts', server: { middlewareMode: true }, appType: 'custom', logLevel: 'error' });
try {
  const { createBlock } = await vite.ssrLoadModule('/src/tzx/types.ts');
  const { serializeTzx, serializeTap, encodeHeader, checksum, encodePokes, checkConsistency, parseTzx, encryptBytes } =
    await vite.ssrLoadModule('/src/tzx/core.ts');
  // Parsing runs in the Rust core, which has to be instantiated first.
  await (await vite.ssrLoadModule('/src/tzx/core.ts')).initCore();

  // ---- helpers ---------------------------------------------------------------

  /** Block of the given id with fields overridden. */
  const block = (id, fields = {}) => Object.assign(createBlock(id), fields);

  /** Flag byte + body + XOR checksum, as the ROM loader expects. */
  const romData = (flag, body) => {
    const d = new Uint8Array(body.length + 2);
    d[0] = flag;
    d.set(body, 1);
    d[d.length - 1] = checksum(d, 0, d.length - 1);
    return d;
  };

  const headerBlock = (h) => block(0x10, { pause: 1000, data: romData(0x00, encodeHeader(h).subarray(1, 18)) });
  const latin1 = (s) => Uint8Array.from(s, (c) => c.charCodeAt(0) & 0xff);

  // ---- a small BASIC program ------------------------------------------------

  const T = {
    BORDER: 0xe7, PAPER: 0xda, INK: 0xd9, CLS: 0xfb, PRINT: 0xf5, LOAD: 0xef, SCREEN$: 0xaa, CODE: 0xaf,
    RANDOMIZE: 0xf9, USR: 0xc0, REM: 0xea, PAUSE: 0xf2, AT: 0xac, LET: 0xf1, FOR: 0xeb, TO: 0xcc, NEXT: 0xf3,
    BEEP: 0xd7, GOTO: 0xec, POKE: 0xf4,
  };
  /** A number as it appears in a program: its digits, then 0x0E and the 5-byte binary form. */
  const num = (n) => [...latin1(String(n)), 0x0e, 0, 0, n & 0xff, (n >> 8) & 0xff, 0];
  const str = (s) => [0x22, ...latin1(s), 0x22];
  const line = (no, ...parts) => {
    const body = [...parts.flat(), 0x0d];
    return [(no >> 8) & 0xff, no & 0xff, body.length & 0xff, (body.length >> 8) & 0xff, ...body];
  };
  const program = (lines) => Uint8Array.from(lines.flat());

  const demoBasic = program([
    line(10, T.REM, ...latin1(' Tapeti demo tape ')),
    line(20, T.BORDER, num(1), 0x3a, T.PAPER, num(1), 0x3a, T.INK, num(7), 0x3a, T.CLS),
    line(30, T.PRINT, T.AT, num(10), 0x2c, num(9), 0x3b, str('Loading...')),
    line(40, T.LOAD, str(''), T.SCREEN$),
    line(50, T.LOAD, str(''), T.CODE),
    line(60, T.RANDOMIZE, T.USR, num(32768)),
  ]);
  const variantBasic = program([
    line(10, T.REM, ...latin1(' Tapeti demo tape, variant ')),
    line(20, T.BORDER, num(0), 0x3a, T.PAPER, num(0), 0x3a, T.INK, num(6), 0x3a, T.CLS),
    line(30, T.PRINT, T.AT, num(10), 0x2c, num(9), 0x3b, str('Loading...')),
    line(40, T.LOAD, str(''), T.SCREEN$),
    line(45, T.FOR, ...latin1('n='), num(1), T.TO, num(3), 0x3a, T.BEEP, ...latin1('.1,n*4'), 0x3a, T.NEXT, ...latin1('n')),
    line(50, T.LOAD, str(''), T.CODE),
    line(60, T.RANDOMIZE, T.USR, num(32768)),
  ]);

  // ---- a screen: the word TAPETI in a chunky 5x7 font, with colour bands ------------

  const FONT = {
    P: ['11110', '10001', '10001', '11110', '10000', '10000', '10000'],
    E: ['11111', '10000', '10000', '11110', '10000', '10000', '11111'],
    T: ['11111', '00100', '00100', '00100', '00100', '00100', '00100'],
    A: ['01110', '10001', '10001', '11111', '10001', '10001', '10001'],
    I: ['11111', '00100', '00100', '00100', '00100', '00100', '11111'],
  };
  const screen = (word, ink, paper, borderStripes) => {
    const scr = new Uint8Array(6912);
    const plot = (x, y) => {
      if (x < 0 || x >= 256 || y < 0 || y >= 192) return;
      const addr = ((y & 0xc0) << 5) | ((y & 7) << 8) | ((y & 0x38) << 2) | (x >> 3);
      scr[addr] |= 0x80 >> (x & 7);
    };
    // Letters at 4x scale: each letter is 20 px wide plus a 4 px gap.
    const scale = 4;
    const width = word.length * 6 * scale - scale;
    const x0 = Math.floor((256 - width) / 2);
    const y0 = Math.floor((192 - 7 * scale) / 2);
    [...word].forEach((ch, i) => {
      FONT[ch].forEach((row, ry) => {
        [...row].forEach((bit, rx) => {
          if (bit !== '1') return;
          for (let dy = 0; dy < scale; dy++) for (let dx = 0; dx < scale; dx++) plot(x0 + (i * 6 + rx) * scale + dx, y0 + ry * scale + dy);
        });
      });
    });
    // A dotted frame so the screen is not empty around the word.
    for (let x = 0; x < 256; x += 2) { plot(x, 8); plot(x + 1, 183); }
    for (let y = 8; y < 184; y += 2) { plot(8, y); plot(247, y + 1); }
    // Attributes: horizontal colour bands, bright text rows.
    for (let row = 0; row < 24; row++) {
      for (let col = 0; col < 32; col++) {
        const band = borderStripes[row % borderStripes.length];
        const inText = row >= (y0 >> 3) && row < ((y0 + 7 * scale + 7) >> 3);
        scr[6144 + row * 32 + col] = inText ? 0x40 | (paper << 3) | ink : (band << 3) | (band === 0 ? 7 : 0);
      }
    }
    return scr;
  };

  // ---- a little machine code for the disassembler ---------------------------

  // ORG 32768: set the border, fill the attributes, then return to BASIC.
  const code = Uint8Array.from([
    0x3e, 0x02,             // ld a,2
    0xd3, 0xfe,             // out (254),a
    0x21, 0x00, 0x58,       // ld hl,22528
    0x11, 0x01, 0x58,       // ld de,22529
    0x01, 0xff, 0x02,       // ld bc,767
    0x36, 0x47,             // ld (hl),0x47
    0xed, 0xb0,             // ldir
    0x06, 0x32,             // ld b,50
    0x76,                   // halt
    0x10, 0xfd,             // djnz -3
    0xc9,                   // ret
  ]);

  // ---- the demo tape ----------------------------------------------------------

  const demoScreen = screen('TAPETI', 7, 1, [1, 1, 5, 5, 4, 4, 6, 6, 2, 2, 3, 3]);
  const romBits = (len) => len * 8;
  const generalized = (body) => {
    // Standard ROM data timings expressed as a generalized data block: pilot tone,
    // sync pulses, then one two-pulse symbol per bit.
    const data = romData(0xff, body);
    return block(0x19, {
      pause: 1000,
      totp: 2, npp: 2,
      pilotSymbols: [{ flags: 0, pulses: [2168, 0] }, { flags: 0, pulses: [667, 735] }],
      pilotStream: [{ symbol: 0, reps: 3223 }, { symbol: 1, reps: 1 }],
      totd: romBits(data.length), npd: 2,
      dataSymbols: [{ flags: 0, pulses: [855, 855] }, { flags: 0, pulses: [1710, 1710] }],
      data,
    });
  };

  const demo = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: 'ROM loader, turbo, pure data, generalized data' },
        { type: 0xff, text: 'Synthetic tape: every block type the editor can create. No copyrighted content.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'demo', length: demoBasic.length, param1: 20, param2: demoBasic.length }),
    block(0x10, { pause: 1000, data: romData(0xff, demoBasic) }),
    headerBlock({ type: 3, typeName: '', name: 'demo.scr', length: 6912, param1: 16384, param2: 32768 }),
    block(0x11, { pause: 1500, pilotLen: 3223, data: romData(0xff, demoScreen) }),
    block(0x21, { name: 'Machine code' }),
    headerBlock({ type: 3, typeName: '', name: 'demo.bin', length: code.length, param1: 32768, param2: 32768 }),
    // The code block built from parts, the way custom loaders do it: a pilot tone looped
    // three times, the two sync pulses, then the data alone. Together they are a standard
    // ROM block, so LOAD "" CODE reads it.
    block(0x24, { count: 3 }),
    block(0x12, { pulseLen: 2168, count: 1075 }),
    block(0x25),
    block(0x13, { pulses: [667, 735] }),
    block(0x14, { pause: 1000, data: romData(0xff, code) }),
    block(0x22),
    // Everything the program loads is above; a 48K stops here.
    block(0x2a),
    generalized(latin1('Generalized data block, ROM timings')),
    block(0x35, {
      ident: 'POKEs           ',
      data: encodePokes({
        description: 'Cheats for the demo',
        trainers: [
          { description: 'Blue border', pokes: [{ page: null, addr: 32769, value: 1, original: 2 }] },
          { description: 'Skip the pause', pokes: [{ page: null, addr: 32785, value: 1, original: 50 }] },
        ],
      }),
    }),
    block(0x33, { entries: [{ type: 0, id: 1, info: 0 }, { type: 0, id: 3, info: 0 }, { type: 4, id: 0, info: 0 }] }),
    block(0x30, { text: 'End of the Tapeti demo tape.' }),
    block(0x20, { pause: 0 }),
  ];

  // ---- the variant: same program, different loader, for the compare modes -------------

  const variantScreen = screen('TAPETI', 6, 0, [0, 0, 2, 2, 0, 0, 3, 3]);
  const direct = () => {
    // A 1 kHz-ish square wave sampled at 79 T-states: 44 samples per half period.
    const samples = 44 * 2 * 40;
    const d = new Uint8Array(Math.ceil(samples / 8));
    for (let i = 0; i < samples; i++) if (Math.floor(i / 44) % 2 === 0) d[i >> 3] |= 0x80 >> (i & 7);
    return block(0x15, { tstates: 79, pause: 0, usedBits: 8, data: d });
  };
  const csw = () => {
    // RLE CSW: one byte per pulse length in samples; 0 introduces a 4-byte length.
    const pulses = [];
    for (let i = 0; i < 100; i++) pulses.push(22, 22);
    pulses.push(0, 0x10, 0x27, 0, 0); // one long 10000-sample pulse
    return block(0x18, { pause: 500, sampleRate: 44100, compression: 1, pulseCount: 201, data: Uint8Array.from(pulses) });
  };

  const variant = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (variant)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x03, text: '2026' },
        { type: 0xff, text: 'Same program as the demo tape with a headerless screen, a select block, a direct recording and a CSW block.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'demo', length: variantBasic.length, param1: 20, param2: variantBasic.length }),
    block(0x10, { pause: 1000, data: romData(0xff, variantBasic) }),
    block(0x31, { time: 3, text: 'Select the screen colours' }),
    block(0x28, { entries: [{ offset: 2, text: 'Yellow on black' }, { offset: 3, text: 'Skip the screen' }] }),
    block(0x2b, { level: 0 }),
    block(0x10, { pause: 1000, data: romData(0xff, variantScreen) }),
    direct(),
    csw(),
    block(0x20, { pause: 0 }),
  ];

  // ---- two SpeedLock tapes, in the form Taper writes them -------------------------------
  //
  // Each SpeedLock block is a group "SpeedLock N block M" holding its train, its marker and its
  // bytes as pure data, the chained sub-blocks each behind a mid-sync. The bytes XOR to 0 as the
  // loader checks them, so the core's group parity check passes.

  /** `body` with the byte appended that makes the whole XOR to 0, the loader's check. */
  const withParity = (body) => Uint8Array.from([...body, checksum(body, 0, body.length)]);
  /** `n` bytes of filler from `seed`, no two runs alike. */
  const filler = (n, seed) => Uint8Array.from({ length: n }, (_, i) => (i * 37 + seed * 11 + (i >> 5)) & 0xff);
  /** A BASIC line of just a REM holding `body`. */
  const remLine = (no, body) => line(no, T.REM, ...body);
  const groupStart = (name) => block(0x21, { name });
  const groupEnd = () => block(0x22);
  const tone = (count) => block(0x12, { pulseLen: 2168, count });
  const pulses = (...list) => block(0x13, { pulses: list.flat() });
  const pair = (half) => [half, half];
  /** The 6-bit marker 111010 the loaders compare, at the data's halves. */
  const marker = (zero, one) => pulses(pair(one), pair(one), pair(one), pair(zero), pair(one), pair(zero));
  /** The 21-bit mid-sync between chained sub-blocks: 00000 then eleven 1s then 00000, two
   *  pulses a bit at 875 and 1,750 T. */
  const midSync = () => pulses(
    ...Array.from({ length: 5 }, () => pair(875)),
    ...Array.from({ length: 11 }, () => pair(1750)),
    ...Array.from({ length: 5 }, () => pair(875)),
  );
  const pureData = (zero, one, data, pause) => block(0x14, { zero, one, usedBits: 8, pause, data });

  // SpeedLock 2: the BASIC loader is a block of exactly 0x6EC bytes with "Protected by SPEEDLOCK"
  // at 0x6A of it, counted from the flag, and "SPEEDLOCK Protection System" 0x1B behind that,
  // which is what names the version. A block's bytes play at 3,100 / 1,550 Hz (564 / 1,129 T).
  const slock2Text = () => {
    const content = new Uint8Array(1746);
    const words = latin1('SYNTHETIC LOADER ');
    for (let i = 0; i < content.length; i++) content[i] = words[i % words.length];
    content.set(latin1('Protected by SPEEDLOCK'), 0x64);
    content.set(latin1('SPEEDLOCK Protection System'), 0x64 + 0x1b);
    return content;
  };
  const slock2Basic = program([remLine(10, slock2Text()), line(20, T.RANDOMIZE, T.USR, num(23760))]);
  if (slock2Basic.length !== 0x6ea) throw new Error(`SpeedLock 2 loader is ${slock2Basic.length} bytes, not 0x6ea`);
  // (byte XOR x) + y, as the loaders store the bytes, so a data window opens them decrypted.
  const slock2Keys = [0x98, 0x0b];
  // A clicking block's and each of its sub-blocks' bytes XOR to 0 on their own.
  const slock2Bytes = (plain) => withParity(encryptBytes(plain, ...slock2Keys));
  /** A clicking train: `cycles` cycles of two bursts of pilot, each behind a click, in a loop of the pattern's
   *  period, then the last burst and the end pair. */
  const clickingTrain = (cycles) => [
    block(0x24, { count: cycles }),
    tone(212), pulses(pair(715)), tone(220), pulses(pair(715)),
    block(0x25),
    tone(212), pulses(pair(3153)),
  ];
  const slock2Block = (data, pause) => pureData(564, 1129, data, pause);
  const speedlock2 = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (SpeedLock 2)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: 'SpeedLock 2: clicking train, marker, chained sub-blocks' },
        { type: 0xff, text: 'Synthetic tape in the form Taper writes a SpeedLock 2 tape. No copyrighted content.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'demo', length: slock2Basic.length, param1: 10, param2: slock2Basic.length }),
    block(0x10, { pause: 1000, data: romData(0xff, slock2Basic) }),
    groupStart('SpeedLock 2 block 1'),
    ...clickingTrain(3),
    marker(564, 1129),
    slock2Block(slock2Bytes(Uint8Array.from([...code, ...filler(256 - code.length, 1)])), 1500),
    groupEnd(),
    groupStart('SpeedLock 2 block 2'),
    ...clickingTrain(2),
    marker(564, 1129),
    slock2Block(slock2Bytes(screen('TAPETI', 2, 0, [0, 0, 1, 1, 0, 0, 2, 2])), 0),
    midSync(),
    slock2Block(slock2Bytes(filler(512, 2)), 0),
    midSync(),
    slock2Block(slock2Bytes(filler(256, 3)), 1000),
    groupEnd(),
    block(0x20, { pause: 0 }),
  ];

  // SpeedLock 7: the BASIC loader's REM holds the code that names the version, 0xF3 (DI) at
  // 0x3C of the block and AF D3 FE (XOR A; OUT (FE),A) at 0x49, counted from the flag.
  const slock7Base = 0xfe00;
  const slock7Text = () => {
    const content = filler(96, 7);
    content[0x36] = 0xf3;
    content.set([0xaf, 0xd3, 0xfe], 0x43);
    // ADD HL,DE; LD DE,nn; ADD HL,DE; PUSH DE: the code the loader sums Block 1's load address from.
    content.set([0x19, 0x11, slock7Base & 0xff, slock7Base >> 8, 0x19, 0xd5], 0x50);
    return content;
  };
  const slock7Basic = program([remLine(10, slock7Text()), line(20, T.RANDOMIZE, T.USR, num(23760))]);
  const slock7Keys = [0xc1, 0x11];
  const slock7NewXor = 0x5a;
  const slock7Encrypt = (plain, xor = slock7Keys[0]) => encryptBytes(plain, xor, slock7Keys[1]);
  const entry = (addr, len) => [addr & 0xff, addr >> 8, (len - 1) & 0xff, (len - 1) >> 8, 0x10];
  const tableAt = 0x23;
  const slock7Screen = screen('TAPETI', 6, 0, [0, 0, 6, 6, 0, 0, 2, 2]);
  const extension = Uint8Array.from([...entry(0xfd80, 2), ...entry(0x8400, 64)]);
  // Block 1, the bootstrap loaded at FE00h: the first call loads a screen, 6,912 bytes; the table at 0x23
  // lists the sub-blocks behind it, five bytes an entry (load position, length less one, page), a length of
  // 0 the end; the epilogue's LD DE,0003h loads four bytes, as the releases that change the key have it.
  const slock7Bootstrap = () => {
    const image = filler(256, 5);
    image.set([0xdd, 0x21, 0x00, 0x40, 0x11, 0xff, 0x1a], 0); // LD IX,4000h; LD DE,1AFFh: the first call
    image.set([...entry(0x8000, 768), ...entry(slock7Base + tableAt + 10, extension.length)], tableAt);
    image.fill(0, tableAt + 10, tableAt + 25); // the end of the table, the extension lands on its first ten bytes
    image.set([0x11, 0x03, 0x00], tableAt + 25); // LD DE,0003h: the epilogue
    return image;
  };
  const compositeTrain = (count) => [
    tone(count),
    pulses(667, 735, pair(714), pair(1429), pair(2147), pair(2147), pair(2147), pair(1429), pair(714)),
    marker(714, 1428),
  ];
  // A block's bytes play at 2,450 / 1,225 Hz (714 / 1,428 T).
  const slock7Block = (data, pause) => pureData(714, 1428, data, pause);
  // Block 2, the chain the loader walks: ten bytes that land on the table's end and extend it by two
  // entries; two bytes that decrypt to LD A,5Ah, which load over the store's LD A,C1h and change the
  // key for every sub-block behind them; the epilogue.
  const chain = [
    slock7Encrypt(slock7Screen),
    slock7Encrypt(filler(768, 1)),
    slock7Encrypt(extension),
    slock7Encrypt(Uint8Array.from([0x3e, slock7NewXor])),
    slock7Encrypt(filler(64, 3), slock7NewXor),
    slock7Encrypt(filler(3, 4), slock7NewXor),
  ];
  // The epilogue's last byte is the parity over the whole chain.
  const chainParity = checksum(Uint8Array.from(chain.flatMap((d) => [...d])), 0, chain.reduce((n, d) => n + d.length, 0));
  chain[chain.length - 1] = Uint8Array.from([...chain[chain.length - 1], chainParity]);
  // The group names carry the keys as the decoder writes them.
  const slock7Group = (n, keys) => `SpeedLock 7 block ${n} (${keys})`;
  const speedlock7 = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (SpeedLock 7)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: 'SpeedLock 7: composite lead-in, marker, sub-blocks from a table' },
        { type: 0xff, text: 'Synthetic tape in the form Taper writes a SpeedLock 7 tape. No copyrighted content.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'demo', length: slock7Basic.length, param1: 10, param2: slock7Basic.length }),
    block(0x10, { pause: 1000, data: romData(0xff, slock7Basic) }),
    groupStart(slock7Group(1, 'XOR C1, ADD 11')),
    ...compositeTrain(260),
    slock7Block(withParity(slock7Encrypt(slock7Bootstrap())), 1500),
    groupEnd(),
    groupStart(slock7Group(2, 'XOR C1, ADD 11; from 5: XOR 5A, ADD 11')),
    ...compositeTrain(130),
    ...chain.flatMap((d, i) => [...(i > 0 ? [midSync()] : []), slock7Block(d, i + 1 === chain.length ? 1000 : 0)]),
    groupEnd(),
    block(0x20, { pause: 0 }),
  ];

  // ---- a second side: turbo blocks with no BASIC loader in front -----------------------
  //
  // The second side of a tape whose loader is on the first: three Turbo Speed blocks at timings a
  // little off any loader's nominals, and nothing in front to name the loader. Block 1 runs straight
  // into block 2's pilot with no pause, and block 3 ends inside a byte.
  const measuredTurbo = (data, pilotLen, usedBits, pause) =>
    block(0x11, { pilot: 2147, sync1: 630, sync2: 945, zero: 602, one: 1093, pilotLen, usedBits, pause, data });
  const secondSide = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (second side)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: 'Turbo blocks with no BASIC loader in front: a tape\'s second side' },
        { type: 0xff, text: 'Synthetic tape: three Turbo Speed blocks at timings measured off a tape, no loader named. No copyrighted content.' },
      ],
    }),
    measuredTurbo(filler(3000, 21), 4100, 8, 0),
    measuredTurbo(filler(2000, 22), 3300, 8, 1000),
    measuredTurbo(filler(1500, 23), 2700, 5, 1000),
    block(0x20, { pause: 0 }),
  ];

  // ---- a BleepLoad tape -----------------------------------------------------------------
  //
  // A sub-block is 0x109 + n bytes between a flag and the ROM's parity byte, at the ROM's timings;
  // the groups behind group 1 are 0x10B bytes each. The tone between groups is a pilot with no sync.
  const bleepLoader = () => {
    const body = filler(512, 31);
    // LD A,8 / LD (FF15h),A sets the first sub-block's length, which the routine reads by
    // LD A,(FF15h) / LD DE,0109h.
    body.set([0x3e, 0x08, 0x32, 0x15, 0xff], 0x16);
    body.set([0x3a, 0x15, 0xff, 0x11, 0x09, 0x01], 0x11f);
    // "Loading" and "Block ?" 0x19 bytes apart name the loader.
    body.set(latin1('Loading'), 0x16e);
    body.set(latin1('Block ?'), 0x187);
    return body;
  };
  // Stored from FE00h: byte 0x102 the index, 0x103 the load address, 0x105 k, and the code the loader
  // jumps to at 0x106 + k with the next length's byte at 0x109 + k.
  /** A sub-block: `n` the loader's count beyond 0x109 (0 for a group's), `k` and `code` where
   *  group 1's loader jumps, `next` the length it sets for the next sub-block, `end` a group's last. */
  const subBlock = ({ n, index, load, k = 2, code = [0xc3, 0x1b, 0xcd], next = 1, end = false }, seed) => {
    const len = 0x10b + n;
    const d = new Uint8Array(len);
    d.set(filler(len, seed));
    d[0] = 0xff;
    d[1] = 0x64;
    d[0x102] = index;
    d[0x103] = load & 0xff;
    d[0x104] = load >> 8;
    d[0x105] = k;
    if (n) {
      d.set(code, 0x106 + k);
      d[0x109 + k] = (next - 1) | 0x40;
    }
    // Byte 0x106 less one is byte 0x104 in a group's last sub-block.
    d[0x106] = (d[0x104] + (end ? 1 : 2)) & 0xff;
    // A group's first has index 0 and the XOR of bytes 2 to 0x108 at 0x109.
    d[0x109] = checksum(d, 2, 0x109);
    if (n) d[0x109 + n] = checksum(d, 1, 0x109 + n);
    d[len - 1] = checksum(d, 0, len - 1);
    return d;
  };
  const bleepBlock = (data, pause) => block(0x11, { pilot: 2168, sync1: 667, sync2: 735, zero: 855, one: 1710, pilotLen: 250, usedBits: 8, pause, data });
  const bleepload = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (BleepLoad)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: 'BleepLoad: a loader block, group 1 as a chain, a tone, group 2' },
        { type: 0xff, text: 'Synthetic tape in the form BleepLoad releases take. No copyrighted content.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'demo', length: demoBasic.length, param1: 10, param2: demoBasic.length }),
    block(0x10, { pause: 1000, data: romData(0xff, demoBasic) }),
    headerBlock({ type: 3, typeName: '', name: 'demo1', length: 512, param1: 0xcd00, param2: 32768 }),
    block(0x10, { pause: 500, data: romData(0xff, bleepLoader()) }),
    // Group 1 is the chain the jumps walk (JP CD1Bh, the loader's loop) until one jumps away
    // (JP 5B00h), whose code reads one sub-block more.
    groupStart('BleepLoad group 1'),
    bleepBlock(subBlock({ n: 8, index: 0, load: 0xc900, next: 5 }, 41), 0),
    bleepBlock(subBlock({ n: 5, index: 1, load: 0xcf00, code: [0xc3, 0x00, 0x5b], next: 3 }, 42), 0),
    bleepBlock(subBlock({ n: 3, index: 2, load: 0x5b00 }, 43), 0),
    groupEnd(),
    tone(1500),
    block(0x20, { pause: 400 }),
    groupStart('BleepLoad group 2'),
    bleepBlock(subBlock({ n: 0, index: 0, load: 0x8000 }, 44), 0),
    bleepBlock(subBlock({ n: 0, index: 1, load: 0x8100, end: true }, 45), 1000),
    groupEnd(),
    block(0x20, { pause: 0 }),
  ];

  // ---- a ZetaLoad tape ------------------------------------------------------------------
  //
  // The BASIC loader prints "Zeta Load -" at 0x40 of its block, which names the loader. A block is a
  // pilot of 32 pairs or more, a sync pair at 2,450 Hz, a five-bit flag at the ROM's speed and the
  // bytes at 3,100 / 1,550 Hz.
  const zetaEncrypt = (plain, key) => {
    const out = new Uint8Array(plain.length);
    for (let i = 0; i < plain.length; i++) { out[i] = (plain[i] ^ 0xff) ^ key.value; key.value = (key.value + 0x35) & 0xff; }
    return out;
  };
  const zetaBasic = program([
    line(10, T.REM, ...latin1(' '.repeat(58) + 'Zeta Load - Tapeti demo')),
    line(20, T.BORDER, num(0), 0x3a, T.PAPER, num(0), 0x3a, T.INK, num(7), 0x3a, T.CLS),
    line(30, T.PRINT, T.AT, num(10), 0x2c, num(9), 0x3b, str('Loading...')),
    line(40, T.RANDOMIZE, T.USR, num(65269)),
  ]);
  const zetaBlock2Len = 96;
  const zetaStretches = [{ len: 32, page: 0x10, addr: 0x8000 }, { len: 16, page: 0x10, addr: 0x5b00 }];
  const zetaBlock1 = () => {
    const plain = filler(175, 51);
    const de = zetaBlock2Len - 1;
    // Block 1's code calls the routine again for Block 2, DE + 1 bytes: LD IX,4000h / LD DE,nn /
    // CALL FD8Ah, at 0x19 of Block 1 once decrypted.
    plain.set([0xdd, 0x21, 0x00, 0x40, 0x11, de & 0xff, de >> 8, 0xcd, 0x8a, 0xfd], 0x19);
    // The table at 0x2F: the 128K page, DE and IX an entry, a page of 0 the end; each entry is a stretch
    // of DE + 1 bytes behind a seven-bit flag.
    let at = 0x2f;
    for (const s of zetaStretches) { plain.set([s.page, (s.len - 1) & 0xff, (s.len - 1) >> 8, s.addr & 0xff, s.addr >> 8], at); at += 5; }
    plain.set([0, 0, 0, 0, 0], at);
    const tape = zetaEncrypt(plain, { value: 0x5a });
    // 176 bytes: 175 stored and a check byte that brings their XOR to 0.
    const d = new Uint8Array(176);
    d.set(tape);
    d[175] = checksum(tape, 0, 175);
    return d;
  };
  const zetaKey = { value: 0x5a };
  const zetaBlock2 = zetaEncrypt(filler(zetaBlock2Len, 52), zetaKey);
  const zetaStretchBytes = zetaStretches.map((s, i) => zetaEncrypt(filler(s.len, 53 + i), zetaKey));
  // One check byte behind the stretches brings the XOR of Block 2, the stretches and itself to 0.
  const zetaTail = zetaBlock2.reduce((x, b) => x ^ b, 0) ^ zetaStretchBytes.reduce((x, s) => x ^ s.reduce((y, b) => y ^ b, 0), 0);
  const zetaTone = (count) => block(0x12, { pulseLen: 2165, count });
  const zetaFlag = (value, bits) => block(0x14, { zero: 856, one: 1712, usedBits: bits, pause: 0, data: Uint8Array.of(value) });
  const zetaData = (data, pause) => pureData(564, 1129, data, pause);
  const zetaload = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (ZetaLoad)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: 'ZetaLoad: a BASIC block, Block 1 with the call and the table, Block 2 with two stretches' },
        { type: 0xff, text: 'Synthetic tape in the form ZetaLoad releases take. No copyrighted content.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'demo', length: zetaBasic.length, param1: 10, param2: zetaBasic.length }),
    block(0x10, { pause: 2000, data: romData(0xff, zetaBasic) }),
    groupStart('ZetaLoad Block 1'),
    zetaTone(1612),
    pulses(714, 714),
    zetaFlag(0xd0, 5),
    zetaData(zetaBlock1(), 1000),
    groupEnd(),
    groupStart('ZetaLoad Block 2'),
    zetaTone(1604),
    pulses(714, 714),
    zetaFlag(0xd0, 5),
    zetaData(zetaBlock2, 0),
    zetaFlag(0xb4, 7),
    zetaData(zetaStretchBytes[0], 0),
    zetaFlag(0xb4, 7),
    zetaData(zetaStretchBytes[1], 0),
    zetaData(Uint8Array.of(zetaTail), 2000),
    groupEnd(),
    // Behind the part the game's own loader reads turbo blocks at the same speed behind the ROM's pilot and
    // sync, each the 128K page byte for a flag, the bytes and the ROM's parity byte.
    block(0x11, { pilot: 2168, sync1: 667, sync2: 735, zero: 564, one: 1129, pilotLen: 4346, usedBits: 8, pause: 1000, data: romData(0x11, filler(256, 55)) }),
    block(0x20, { pause: 0 }),
  ];

  // ---- a Softlock tape -------------------------------------------------------------------
  //
  // The BASIC loader prints "*LOADING*" and POKEs 23613,0 with other numbers hidden behind the listed
  // ones; the text at 0x42 and the POKE's bytes at 0x55 of its block name the loader. The pilot is
  // 2,165 T, the sync 714 / 714, the bits 673 / 1,346.
  const mirror = (b) => { let m = 0; for (let i = 0; i < 8; i++) m |= ((b >> i) & 1) << (7 - i); return m; };
  const mirrored = (bytes) => Uint8Array.from(bytes, mirror);
  const softBasic = (() => {
    const line20 = line(20, T.PRINT, T.AT, num(21), 0x2c, num(11), 0x3b, 0x22, ...latin1('*LOADING*'), 0x11, 0x00, 0x10, 0x07, 0x22);
    const poke = [...latin1('23613'), 0x0e, 0x00, 0x00, 0x8b, 0x4e, 0x00, 0x2c, 0x30, 0x0e, 0x00, 0x00, 0xff, 0x00, 0x00];
    const line30 = line(30, T.POKE, ...poke);
    const line40 = line(40, T.RANDOMIZE, T.USR, num(65280));
    // Line 10's REM pads the program so that LOADING lands at 0x42 of the block, flag counted; the
    // POKE's bytes then lie 19 behind it, at 0x55.
    const atL = line20.length - 14;
    const text = ' Tapeti demo (Softlock)'.padEnd(0x42 - 1 - 6 - atL);
    return program([line(10, T.REM, ...latin1(text)), line20, line30, line40]);
  })();
  const softBlock = romData(0xff, softBasic);
  if (String.fromCharCode(...softBlock.subarray(0x42, 0x49)) !== 'LOADING' || softBlock[0x55] !== 0x32 || softBlock[0x5e] !== 0x4e) {
    throw new Error('the Softlock signature is not at its offsets');
  }
  const SOFT_HEAD = [0x3b, 0x3b, 0xcd, 0x70, 0xff, 0x7d, 0xdd, 0x6f, 0xcd, 0x70, 0xff, 0x7d, 0xdd, 0x67, 0xdd, 0xe5, 0xcd, 0x70, 0xff, 0x7d, 0xdd, 0x6f, 0xcd, 0x70, 0xff, 0x7d, 0xdd, 0x67];
  const SOFT_TAIL_E = [0xdd, 0x7d, 0xdd, 0xb4, 0xc8, 0xd1, 0xc3, 0x70, 0xff];
  const softWalk = [...SOFT_HEAD, ...SOFT_TAIL_E];
  // The first block: a flag, 0x1C00 bytes stored from 4000h and a check byte that folds the block to 0.
  // It writes the walk at 5B00, and the loader's copy of LD-BYTES at FF00 returns into it.
  const softFirst = () => {
    const stored = filler(0x1c00, 61);
    stored.set(softWalk, 0x1b00);
    const d = new Uint8Array(0x1c02);
    d[0] = 0xff;
    d.set(mirrored(stored), 1);
    d[0x1c01] = checksum(d, 0, 0x1c01);
    return d;
  };
  // Each step calls the copy for four bytes, a count and an address (each byte stored mirrored, least
  // significant bit first), runs the tail at 5B1C and loads count + 1 bytes at the address, the last
  // a check byte that folds the step to 0, with no pilot and no sync between.
  /** A step's four bytes and its sub-block, `stored` first and filler behind, the pair folding to 0. */
  const softStep = (count, address, stored, seed) => {
    const desc = mirrored([count & 0xff, count >> 8, address & 0xff, address >> 8]);
    const body = filler(count, seed);
    body.set(stored, 0);
    const sub = new Uint8Array(count + 1);
    sub.set(mirrored(body));
    sub[count] = checksum(desc, 0, 4) ^ checksum(sub, 0, count);
    return [pureData(673, 1346, desc, 0), pureData(673, 1346, sub, 0)];
  };
  const softlock = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (Softlock)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: 'Softlock: a BASIC block, then one stream: the first block with the walk and sub-blocks through each tail' },
        { type: 0xff, text: 'Synthetic tape in the form Softlock releases take. No copyrighted content.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'softlock', length: softBasic.length, param1: 10, param2: softBasic.length }),
    block(0x10, { pause: 2000, data: softBlock }),
    groupStart('Softlock group 1'),
    block(0x11, { pilot: 2165, sync1: 714, sync2: 714, zero: 673, one: 1346, pilotLen: 8300, usedBits: 8, pause: 0, data: softFirst() }),
    // A load at 5B1C writes a new tail (INC IXH, LD IY,nn, DEC IXH); one at 5B00 is the head back or the
    // title's code, which ends the walk.
    ...softStep(0x20, 0x8000, [], 62),
    ...softStep(2, 0x5b1c, [0xdd, 0x24], 63),
    ...softStep(0x10, 0x9b00, [], 64),
    ...softStep(5, 0x5a1c, [0xfd, 0x21, 0xd4, 0x23, 0x00], 65),
    ...softStep(0x64, 0x5b00, softWalk, 66),
    ...softStep(2, 0x5b1c, [0xdd, 0x25], 67),
    ...softStep(0x30, 0x5c00, [0xaf, 0xd3, 0xfe, 0x21, 0x00, 0xac], 68),
    // One byte that nothing reads.
    pureData(673, 1346, Uint8Array.of(0x00), 2000),
    groupEnd(),
    block(0x20, { pause: 0 }),
  ];

  // ---- a Biturbo tape --------------------------------------------------------------------
  //
  // Each program is a part: a ROM Program header, a standard block of one BASIC line (the part header)
  // whose hidden number runs the code at byte 91, then the part's blocks. The decoder reads the code's
  // list of loads as instructions and knows a routine by the bytes of its loops, so those are exact.
  const BITURBO_PIECES = [
    [0x00, [0x3e]],
    [0x02, [0x37, 0x14, 0x08, 0x15, 0xf3, 0xdb, 0xfe, 0x1f, 0xe6, 0x20, 0xf6]],
    [0x0e, [
      0x4f, 0xbf, 0xc0, 0xcd, 0xcd, 0xff, 0x30, 0xfa, 0x21, 0x15, 0x04, 0x10, 0xfe, 0x2b, 0x7c, 0xb5,
      0x20, 0xf9, 0xcd, 0xc9, 0xff, 0x30, 0xeb, 0x06, 0x9c, 0xcd, 0xc9, 0xff, 0x30, 0xe4, 0x3e, 0xc6,
      0xb8, 0x30, 0xe0, 0x24, 0x20, 0xf1, 0x06, 0xc9, 0xcd, 0xcd, 0xff, 0x30, 0xd5, 0x78, 0xfe, 0xd4,
      0x30, 0xf4, 0xcd, 0xcd, 0xff, 0xd0, 0x79, 0xee, 0x03, 0x4f, 0x26, 0x00, 0x06, 0xd0, 0x18, 0x18,
      0x08, 0x20, 0x05, 0xdd, 0x75, 0x00, 0x18, 0x0a, 0xcb, 0x11, 0xad, 0xc0, 0x79, 0x1f, 0x4f, 0x13,
      0x18, 0x02, 0xdd, 0x23, 0x1b, 0x08, 0x06, 0xd2, 0x2e, 0x01, 0xcd, 0xc9, 0xff, 0xd0, 0x3e, 0xdc,
      0xb8, 0xcb, 0x15, 0x06, 0xd0, 0xd2, 0xb3, 0xff, 0x7c, 0xad, 0x67, 0x7a, 0xb3, 0x20, 0xd1, 0xc9,
      0xcd, 0xcd, 0xff, 0xd0, 0x3e, 0x0d, 0x3d, 0x20, 0xfd, 0xa7, 0x04, 0xc8, 0x3e, 0x7f, 0xdb, 0xfe,
      0x1f, 0xa9, 0xe6, 0x20, 0x28, 0xf4, 0x79, 0x2f, 0x4f,
    ]],
  ];
  const BITURBO_II_PIECES = [
    [0x00, [0x31, 0xfe, 0xfd, 0x21, 0x87, 0xfd, 0xe5, 0x37, 0x3e]],
    [0x0a, [
      0x14, 0x08, 0x15, 0xf3, 0xd5, 0xd9, 0xe1, 0x11, 0x00, 0x00, 0x01, 0x40, 0x00, 0xa7, 0xed, 0x42,
      0x38, 0x0c, 0x7b, 0xc6, 0x01, 0x27, 0x5f, 0x7a, 0xce, 0x00, 0x27, 0x57, 0x18, 0xef, 0x26, 0x3d,
      0x01, 0x01, 0x40, 0xd9, 0x3e, 0x0f, 0xd3, 0xfe, 0xdb, 0xfe, 0x1f, 0xe6, 0x20, 0xf6,
    ]],
    [0x39, [
      0x4f, 0xbf, 0xc0, 0xcd, 0xea, 0xfe, 0x30, 0xfa, 0x21, 0x15, 0x04, 0x10, 0xfe, 0x2b, 0x7c, 0xb5,
      0x20, 0xf9, 0xcd, 0xe6, 0xfe, 0x30, 0xeb, 0x06, 0x9c, 0xcd, 0xe6, 0xfe, 0x30, 0xe4, 0x3e, 0xc6,
      0xb8, 0x30, 0xe0, 0x24, 0x20, 0xf1, 0x06, 0xc9, 0xcd, 0xea, 0xfe, 0x30, 0xd5, 0x78, 0xfe, 0xd4,
      0x30, 0xf4, 0xcd, 0xea, 0xfe, 0xd0, 0x79, 0xe6, 0xf8, 0x4f, 0xfd, 0x21, 0x54, 0xff, 0x06, 0x07,
      0x10, 0xfe, 0x60, 0x06, 0xb0, 0x18, 0x20, 0x08, 0x20, 0x08, 0x30, 0x10, 0xdd, 0x75, 0x00, 0x00,
      0x18, 0x0f, 0xcb, 0x11, 0xad, 0xc0, 0x79, 0x1f, 0x4f, 0x13, 0x18, 0x07, 0xdd, 0x7e, 0x00, 0xad,
      0xc0, 0xdd, 0x23, 0x1b, 0x08, 0x06, 0xb0, 0x2e, 0x01, 0xcd, 0xc8, 0xfe, 0xd0, 0x3e, 0xc9, 0xb8,
      0xcb, 0x15, 0x06, 0xb0, 0xd2, 0x24, 0xff, 0x7c, 0xad, 0x67, 0x7a, 0xb3, 0x20, 0xc9, 0x7c, 0xfe,
      0x01, 0xd2, 0x87, 0xfd, 0xdd, 0xe3, 0xf1, 0xfe, 0x9b, 0xca,
    ]],
    [0xc5, [0xc3]],
    [0xc8, [
      0xcd, 0xd1, 0xfe, 0xd0, 0x3e, 0x10, 0x3d, 0x20, 0xfd, 0xa7, 0x04, 0xc8, 0x3e, 0x7f, 0xdb, 0xfe,
      0x1f, 0xa9, 0xe6, 0x20, 0x28, 0xf4, 0x79, 0x2f, 0x4f, 0xcd, 0x00, 0xff, 0x37, 0xc9, 0xcd, 0xea,
      0xfe, 0xd0, 0x3e, 0x16, 0x3d, 0x20, 0xfd, 0xa7, 0x04, 0xc8, 0x3e, 0x7f, 0xdb, 0xfe, 0x1f, 0xa9,
      0xd8, 0xe6, 0x20, 0x28, 0xf3, 0x79, 0x2f, 0x4f,
    ]],
    [0x124, [
      0xd9, 0x0d, 0xca, 0x31, 0xff, 0xfd, 0xe9, 0xfd, 0xe1, 0xd9, 0xc3, 0xa2, 0xfe, 0x0e, 0x07, 0x05,
      0xca, 0x40, 0xff, 0x3e, 0x04, 0x3d, 0x20, 0xfd, 0xd9, 0xc3, 0xa2, 0xfe, 0x7b, 0xd6, 0x01, 0x27,
      0x5f, 0x7a, 0x98, 0x27, 0x57, 0x06, 0x40, 0xfd, 0x21, 0x54, 0xff, 0x26, 0x3d, 0xc3, 0x3c, 0xff,
    ]],
    // The border routine at 0x100 past its first instruction, which it writes over itself.
    [0x102, [
      0xe6, 0x07, 0xf6, 0x08, 0xd3, 0xfe, 0x7c, 0xfe, 0xff, 0x20, 0x0c, 0x3e, 0xed, 0x32, 0x00, 0xff,
      0x3e, 0x5f, 0x32, 0x01, 0xff, 0x37, 0xc9, 0x3e, 0x78, 0x32, 0x00, 0xff, 0xaf, 0x32, 0x01, 0xff,
      0x37, 0xc9,
    ]],
  ];
  /** A number as a part header's line holds it: `shown` in digits, then 0x0E and the five bytes of `v`. */
  const hidden = (shown, v) => [...latin1(shown), 0x0e, 0, 0, v & 0xff, v >> 8, 0];
  const lo = (v) => v & 0xff;
  const hi = (v) => v >> 8;
  /** Memory from `at`, written a piece at a time at its address. */
  const mem = (at, len) => {
    const bytes = new Uint8Array(len);
    const put = (a, b) => bytes.set(b, a - at);
    return { bytes, put, pieces: (base, pieces) => pieces.forEach(([off, b]) => put(base + off, b)) };
  };
  /**
   * A part header's block of `total` bytes: the line PAPER NOT PI: BORDER NOT PI: INK NOT PI: CLS:
   * RANDOMIZE USR (PEEK 23635+256*PEEK 23636+56) with 91 behind the "56", then AT 0,0; the title
   * (at 0x49 of the block), the stub at byte 91 of the program copying `image` to `dest`, filler,
   * the flag and the check byte.
   */
  const partHeader = (title, dest, image, total) => {
    const body = [
      T.PAPER, 0xc3, 0xa7, 0x3a, T.BORDER, 0xc3, 0xa7, 0x3a, T.INK, 0xc3, 0xa7, 0x3a, T.CLS, 0x3a,
      T.RANDOMIZE, T.USR, 0x28, 0xbe, ...hidden('23635', 23635), 0x2b, ...hidden('256', 256), 0x2a, 0xbe,
      ...hidden('23636', 23636), 0x2b, ...hidden('56', 91), 0x29, 0x3a, 0x16, 0, 0, 0x7f, 0x20, ...latin1(title),
    ];
    const program = new Uint8Array(total - 2).fill(0x80);
    program.set([0, 0, 90, 0, ...body]);
    program.fill(0x06, 4 + body.length, 91);
    // The stub at byte 91 copies the rest of the program high and jumps to it: a list of loads, each
    // LD IX,address; LD DE,count and a call into one of the loader's two routines, which the copy
    // carries behind the list.
    program.set([0xf3, 0x31, 0, 0, 0x21, 0x13, 0, 0x09, 0x11, lo(dest), hi(dest), 0x01, lo(image.length), hi(image.length), 0xed, 0xb0, 0xc3, lo(dest), hi(dest)], 91);
    program.set(image, 110);
    return romData(0xff, program);
  };
  /** LD IX,load; LD DE,len and CALL FF4Bh. */
  const slot = (load, len) => [0xdd, 0x21, lo(load), hi(load), 0x11, lo(len), hi(len), 0xcd, 0x4b, 0xff];
  // Type 2: two slots at FF30, EI; LD SP,0; JP game, and the routine at FF4B with flag FF, the
  // lock's border and AND 04h; OR 08h; OUT (FEh),A; SCF; RET on the way out of an edge. The text
  // G.B. MAX at 0x49 names the loader.
  const type2 = (() => {
    const m = mem(0xff30, 0xbc);
    m.put(0xff30, slot(0x4000, 0x1b00));
    m.put(0xff3a, slot(0x6000, 0x400));
    m.put(0xff44, [0xfb, 0x31, 0, 0, 0xc3, 0x00, 0x60]);
    m.pieces(0xff4b, BITURBO_PIECES);
    m.put(0xff4c, [0xff]);
    m.put(0xff58, [0x04]);
    m.put(0xffe2, [0xe6, 0x04, 0xf6, 0x08, 0xd3, 0xfe, 0x37, 0xc9]);
    return partHeader('G.B. MAX  TAPETI DEMO PART 1', 0xff30, m.bytes, 300);
  })();
  // Type 3, the counter form: the image at FC71 counts screens at FFFF (CP 2) and loads each through
  // BITURBO II at FE00: LD HL,FFFFh; INC (HL); LD IX,8000h; LD DE,1B00h; JP FE00h.
  const type3 = (() => {
    const m = mem(0xfc71, 0x38e);
    m.put(0xfc71, [0x21, 0xff, 0xff, 0x34, 0xdd, 0x21, 0x00, 0x80, 0x11, 0x00, 0x1b, 0xc3, 0x00, 0xfe]);
    // The tail's screen target copies the screen down, LD A,(FFFFh); CP 2; JR Z,game; JP back.
    m.put(0xfc90, [0x21, 0x00, 0x80, 0x11, 0x00, 0x40, 0x01, 0x00, 0x1b, 0xed, 0xb0, 0x3a, 0xff, 0xff, 0xfe, 0x02, 0x28, 0x03, 0xc3, 0x71, 0xfc]);
    m.put(0xfca5, [0xdd, 0x21, 0x00, 0x60, 0x11, 0x00, 0x06, 0xc3, 0x00, 0xfe]);
    // The tail's other target: XOR A; OUT (FEh),A; LD R,A; IM 1; LD IY,5C3Ah; JP game.
    m.put(0xfcc0, [0xaf, 0xd3, 0xfe, 0xed, 0x4f, 0xed, 0x56, 0xfd, 0x21, 0x3a, 0x5c, 0xc3, 0x00, 0x60]);
    // The texts BITURBO II at 0x130 and BITURBO DUE at 0x160 of the block name the loader; they lie at
    // image offsets 0xC1 and 0xF1.
    m.put(0xfd32, latin1('BITURBO II '));
    m.put(0xfd62, latin1('BITURBO DUE '));
    // BITURBO II at FE00 with flag FF and the lock's border.
    m.pieces(0xfe00, BITURBO_II_PIECES);
    m.put(0xfe09, [0xff]);
    m.put(0xfe38, [0x02]);
    // The tail's two targets: a load ending at 9B00 goes back to the screen's code, any other on to
    // the game's.
    m.put(0xfec3, [0x90, 0xfc]);
    m.put(0xfec6, [0xc0, 0xfc]);
    // The border routine in the state a save leaves it.
    m.put(0xff00, [0x78, 0x00]);
    return partHeader('TAPETI DEMO PART 2', 0xfc71, m.bytes, 1025);
  })();
  if (String.fromCharCode(...type2.subarray(0x49, 0x51)) !== 'G.B. MAX' || String.fromCharCode(...type3.subarray(0x130, 0x13a)) !== 'BITURBO II' || String.fromCharCode(...type3.subarray(0x160, 0x168)) !== 'BITURBO ') {
    throw new Error('the Biturbo signatures are not at their offsets');
  }
  const biturboBlock = (zero, one, pilotLen, pause, body) => block(0x11, { pilot: 2165, sync1: 714, sync2: 714, zero, one, pilotLen, usedBits: 8, pause, data: romData(0xff, body) });
  const biturbo = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (Biturbo)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: 'Biturbo: two parts, each a header whose code loads its blocks, of type 2 and of type 3 in the counter form, and a block of the menu behind them' },
        { type: 0xff, text: 'Synthetic tape in the form Biturbo releases take. No copyrighted content.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'part 1', length: type2.length - 2, param1: 0, param2: type2.length - 2 }),
    block(0x10, { pause: 1000, data: type2 }),
    // Type 2's blocks: a screen (pause 0) and a short game.
    biturboBlock(486, 833, 3230, 0, screen('TAPETI', 7, 2, [2, 2, 6, 6, 4, 4, 5, 5])),
    biturboBlock(486, 833, 3230, 1000, filler(0x400, 71)),
    headerBlock({ type: 0, typeName: '', name: 'part 2', length: type3.length - 2, param1: 0, param2: type3.length - 2 }),
    block(0x10, { pause: 1000, data: type3 }),
    biturboBlock(700, 1291, 3300, 0, screen('TAPE', 7, 0, [0, 0, 1, 1, 0, 0, 2, 2])),
    biturboBlock(700, 1291, 3300, 0, screen('TAPETI', 0, 6, [6, 6, 2, 2, 6, 6, 4, 4])),
    biturboBlock(700, 1291, 3300, 1000, filler(0x600, 72)),
    // The menu's block, which the ROM's loop reads right.
    block(0x11, { pilot: 2168, sync1: 667, sync2: 735, zero: 760, one: 1516, pilotLen: 3223, usedBits: 8, pause: 1000, data: romData(0xff, filler(0x300, 73)) }),
    block(0x20, { pause: 0 }),
  ];

  // ---- a Dinaload tape -------------------------------------------------------------------
  //
  // Dinaload's loader block (a CODE block, "cargador") carries the routine that loads every sub-block and
  // the getter that hands the buffer out a byte at a time. The releases encrypt Dinaload's block in
  // layers; this one is plain, as Poliload's are.
  const dinaLoader = (len, at, mask, buffer, count) => {
    const body = filler(len, 51);
    // The getter: LD C,A; INC A; AND 7Fh; LD (nn),A; LD HL,buffer; LD B,0; ADD HL,BC; LD A,(HL); XOR C.
    // Its mask and the copy filling its buffer name the loader, Dinaload's by AND 7Fh and Poliload's
    // by AND 1Fh.
    body.set([0x4f, 0x3c, 0xe6, mask, 0x32, 0x28, 0x63, 0x21, buffer & 0xff, buffer >> 8, 0x06, 0x00, 0x09, 0x7e, 0xa9, 0xc9], at);
    // The copy: LD IX,buffer; LD DE,count; LD A,FFh; SCF; INC D; EX AF,AF'; DEC D. The count says how long
    // a sub-block is on tape: a flag, the count, the parity byte; 131 bytes for Dinaload's 128 and a
    // sequence byte, 36 for Poliload's 32 and two.
    body.set([0xdd, 0x21, buffer & 0xff, buffer >> 8, 0x11, count & 0xff, count >> 8, 0x3e, 0xff, 0x37, 0x14, 0x08, 0x15, 0x3a, 0xd8, 0xfc], at + 0x100);
    return body;
  };
  const dinaBlock = (data, pilotLen, pause) => block(0x11, { pilot: 2168, sync1: 667, sync2: 735, zero: 855, one: 1710, pilotLen, usedBits: 8, pause, data });
  // A group's first sub-block plays behind a data block's pilot (Poliload's behind a tone of its own), since
  // the loader loads a group in one call and the saver marks each call's first.
  /** A group of `count` sub-blocks of `len` bytes each between flag and parity byte, the first
   *  behind `tone` half-waves and the rest behind 13, `pause` ms behind each and `last` behind the last. */
  const dinaGroup = (name, count, len, tone, pause, last, seed) => {
    const blocks = [groupStart(name)];
    for (let i = 0; i < count; i++) {
      blocks.push(dinaBlock(romData(0xff, filler(len, seed + i)), i === 0 ? tone : 13, i + 1 === count ? last : pause));
    }
    blocks.push(groupEnd());
    return blocks;
  };
  const dinaload = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (Dinaload)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: 'Dinaload: a BASIC block, a loader block, two groups of sub-blocks; then a Poliload loader block and its group' },
        { type: 0xff, text: 'Synthetic tape in the form Dinaload and Poliload releases take. No copyrighted content.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'CARGADOR', length: demoBasic.length, param1: 1, param2: demoBasic.length }),
    block(0x10, { pause: 1000, data: romData(0xff, demoBasic) }),
    headerBlock({ type: 3, typeName: '', name: 'cargador', length: 852, param1: 0xf100, param2: 32768 }),
    block(0x10, { pause: 1000, data: romData(0xff, dinaLoader(852, 0x80, 0x7f, 0xfb91, 0x81)) }),
    ...dinaGroup('Dinaload group 1', 12, 129, 3220, 8, 1000, 61),
    ...dinaGroup('Dinaload group 2', 12, 129, 3220, 8, 1000, 81),
    headerBlock({ type: 3, typeName: '', name: 'AMC1LD', length: 2048, param1: 0xf800, param2: 32768 }),
    block(0x10, { pause: 1000, data: romData(0xff, dinaLoader(2048, 0x400, 0x1f, 0x6306, 0x22)) }),
    ...dinaGroup('Poliload group 3', 12, 34, 138, 8, 3000, 101),
    block(0x20, { pause: 0 }),
  ];

  // ---- an Edge tape ----------------------------------------------------------------------
  //
  // Edge's BASIC loader is one REM line with a stub that copies the 256 bytes behind it to FF00 and
  // jumps there. The decoder knows the routine by its lock and its bit loop's compare and reads the
  // table from the head and the jump that gives the base, so those are exact, at their offsets.
  const EDGE_LOCK = [
    0x2e, 0x18, 0x10, 0xfe, 0x2d, 0x20, 0xfb, 0xcd, 0xe3, 0x05, 0x30, 0xec, 0x26, 0xc4, 0x2e, 0x00, 0x06,
    0x9c, 0xcd, 0xe3, 0x05, 0x30, 0xe1, 0x3e, 0xc6, 0xb8, 0x30, 0xdf, 0x24, 0x20, 0xf1,
  ];
  const EDGE_COMPARE = [0x3e, 0xbd, 0xb8, 0xcb, 0x15, 0x06, 0xb0];
  const EDGE_WALK = [0xc5, 0x11, 0xfa, 0xff, 0x19, 0xe5, 0x5e, 0x23, 0x56, 0x23, 0x4e, 0x23, 0x46, 0xc5, 0xdd, 0xe1];
  /** The routine with a table of `entries` (count and address each) and the jump into `game`. */
  const edgeRoutine = (entries, game) => {
    const code = filler(256, 53);
    code.set([0x31, 0xff, 0xff, 0x21, 0xc7, 0xff, 0x06, entries.length], 0);
    code.set(EDGE_WALK, 8);
    code.set(EDGE_LOCK, 0x2e);
    code.set(EDGE_COMPARE, 0x77);
    code.set([0xd2, 0x72, 0xff], 0x7e);
    // The jump into the game, which loads anything more through the ROM.
    code.set([0xc3, game & 0xff, game >> 8], 0x96);
    // One block for each entry, six bytes walked down from FFC7 (a count and an address): DE + 1
    // bytes on tape with the parity byte last.
    entries.forEach(([count, at], k) => code.set([count & 0xff, count >> 8, at & 0xff, at >> 8, 0x00, 0x5d], 0xc7 - 6 * (k + 1)));
    return code;
  };
  const EDGE_STUB = [0x21, 0xe3, 0x5c, 0x11, 0x00, 0xff, 0x01, 0x00, 0x01, 0xed, 0xb0, 0xc3, 0x00, 0xff];
  const edgeBasic = program([
    line(1, T.REM, ...latin1('     '), ...EDGE_STUB, ...edgeRoutine([[0x1b00, 0x4000], [0x1000, 0x6000]], 0x6100)),
    line(2, T.RANDOMIZE, T.USR, num(23765)),
  ]);
  const edgeBlock = (body, pause) => block(0x11, { pilot: 2168, sync1: 667, sync2: 735, zero: 550, one: 1100, pilotLen: 250, usedBits: 8, pause, data: withParity(body) });
  const edge = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (Edge)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: 'Edge: a BASIC loader carrying the routine and its table, a screen and a game at its speed, then a block the game loads through the ROM' },
        { type: 0xff, text: 'Synthetic tape in the form Edge releases take. No copyrighted content.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'demo', length: edgeBasic.length, param1: 1, param2: edgeBasic.length }),
    block(0x10, { pause: 0, data: romData(0xff, edgeBasic) }),
    edgeBlock(screen('TAPETI', 7, 1, [1, 1, 5, 5, 1, 1, 3, 3]), 0),
    edgeBlock(filler(0x1000, 54), 1000),
    block(0x10, { pause: 1000, data: romData(0xff, filler(0x300, 55)) }),
    block(0x20, { pause: 0 }),
  ];

  // ---- a G.B. Max tape --------------------------------------------------------------------
  //
  // G.B. Max's plain loader is a BASIC line 0 whose REM holds code: it copies the 0xB2 bytes 0x80 into the
  // program to FF4D and calls them with LD IX / LD DE / XOR A / SCF for each block. The decoder knows the
  // routine by its edge routine and its bit loop's compare, so those are here byte for byte, in filler.
  const GBMAX_COMPARE = [0x3e, 0xe1, 0xb8, 0xcb, 0x15, 0x06, 0xd2];
  const GBMAX_EDGE = [
    0x3e, 0x0f, 0x3d, 0x20, 0xfd, 0xa7, 0x04, 0xc8, 0x3e, 0x7f, 0xdb, 0xfe, 0x1f, 0xd0, 0xa9, 0xe6, 0x20,
    0x28, 0xf3, 0x79, 0x2f, 0x4f, 0xf5, 0xa0, 0xe6, 0x07, 0xf6, 0x08, 0xd3, 0xfe, 0xf1, 0x37, 0xc9,
  ];
  const gbmaxRoutine = () => {
    const code = filler(0xb2, 63);
    code.set(GBMAX_COMPARE, 0x78);
    code.set(GBMAX_EDGE, 0x91);
    return code;
  };
  // Line 0's number, length and REM come before the REM's text: 0x80 into the program is 0x7B in.
  const gbmaxBasic = program([
    line(0, T.REM, ...filler(0x7b, 64), ...gbmaxRoutine()),
    line(10, T.RANDOMIZE, T.USR, num(23760)),
  ]);
  // Flag 0x00 at 566 / 1,133 T behind the ROM's pilot, both sync pulses at 714 T.
  const gbmaxBlock = (body, pause) => block(0x11, { pilot: 2165, sync1: 714, sync2: 714, zero: 566, one: 1133, pilotLen: 8100, usedBits: 8, pause, data: romData(0x00, body) });
  const gbmax = [
    block(0x32, {
      entries: [
        { type: 0x00, text: 'Tapeti demo (G.B. Max)' },
        { type: 0x01, text: 'Tapeti project' },
        { type: 0x02, text: 'scripts/make-samples.mjs' },
        { type: 0x03, text: '2026' },
        { type: 0x05, text: 'Demonstration' },
        { type: 0x07, text: "G.B. Max: a BASIC loader whose REM carries the routine, a screen and a game at its speed, then a block the ROM reads" },
        { type: 0xff, text: 'Synthetic tape in the form the plain G.B. Max releases take. No copyrighted content.' },
      ],
    }),
    headerBlock({ type: 0, typeName: '', name: 'demo', length: gbmaxBasic.length, param1: 0, param2: gbmaxBasic.length }),
    block(0x10, { pause: 0, data: romData(0xff, gbmaxBasic) }),
    gbmaxBlock(screen('TAPETI', 2, 6, [6, 6, 2, 2, 6, 6, 0, 0]), 0),
    gbmaxBlock(filler(0x1000, 65), 1000),
    block(0x10, { pause: 1000, data: romData(0xff, filler(0x300, 66)) }),
    block(0x20, { pause: 0 }),
  ];

  // ---- write and verify -----------------------------------------------------

  fs.mkdirSync(OUT, { recursive: true });
  let failed = false;
  const write = (name, bytes) => {
    fs.writeFileSync(path.join(OUT, name), bytes);
    console.log(`${name}: ${bytes.length} bytes`);
  };
  const verify = (name, blocks) => {
    const bytes = serializeTzx(blocks);
    const parsed = parseTzx(bytes);
    const issues = [...parsed.warnings.map((w) => `parse: ${w}`), ...checkConsistency(parsed.blocks).filter((i) => i.severity !== 'info').map((i) => `block ${i.block + 1}: ${i.message}`)];
    for (const i of issues) console.log(`  ${name}: ${i}`);
    if (issues.length) failed = true;
    return bytes;
  };
  write('Tapeti demo.tzx', verify('demo', demo));
  write('Tapeti demo (variant).tzx', verify('variant', variant));
  write('Tapeti demo.tap', serializeTap(demo).bytes);
  write('Tapeti demo (SpeedLock 2).tzx', verify('SpeedLock 2', speedlock2));
  write('Tapeti demo (SpeedLock 7).tzx', verify('SpeedLock 7', speedlock7));
  write('Tapeti demo (second side).tzx', verify('second side', secondSide));
  write('Tapeti demo (BleepLoad).tzx', verify('BleepLoad', bleepload));
  write('Tapeti demo (ZetaLoad).tzx', verify('ZetaLoad', zetaload));
  write('Tapeti demo (Softlock).tzx', verify('Softlock', softlock));
  write('Tapeti demo (Biturbo).tzx', verify('Biturbo', biturbo));
  write('Tapeti demo (Dinaload).tzx', verify('Dinaload', dinaload));
  write('Tapeti demo (Edge).tzx', verify('Edge', edge));
  write('Tapeti demo (G.B. Max).tzx', verify('G.B. Max', gbmax));
  if (failed) {
    console.error('The generated tapes have consistency problems.');
    process.exitCode = 1;
  }
} finally {
  await vite.close();
}
