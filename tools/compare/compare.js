// Те же четыре задачи, что в compare.flick (сравнение скорости, run.sh).
// В JavaScript нет 32-битных дробных: `Math.fround` после каждого действия даёт ровно их
// (V8 переводит это в действия float32). 64-битный xorshift — двумя 32-битными половинами.
"use strict";
const f = Math.fround;

function escape(real, imaginary) {
  let x = 0, y = 0, count = 0;
  while (count < 64 && f(f(x * x) + f(y * y)) <= 4) {
    const next = f(f(f(x * x) - f(y * y)) + real);
    y = f(f(f(2 * x) * y) + imaginary);
    x = next;
    count++;
  }
  return count;
}

function mandelbrot() {
  let total = 0;
  for (let row = 0; row < 384; row++) {
    const imaginary = f(f(row / 192) - 1);
    for (let column = 0; column < 384; column++) {
      const real = f(f(column / 128) - 2);
      total += escape(real, imaginary);
    }
  }
  return total;
}

const ProjectileCount = 65536;

// Как пишут быстрый JavaScript: поля в типизированных массивах.
function projectiles() {
  const position = new Float32Array(ProjectileCount * 3);
  const velocity = new Float32Array(ProjectileCount * 3);
  const bounces = new Uint32Array(ProjectileCount);
  for (let i = 0; i < ProjectileCount; i++) {
    position[i * 3 + 1] = 1;
    velocity[i * 3] = 3;
    velocity[i * 3 + 1] = 9;
    velocity[i * 3 + 2] = 1.5;
  }
  const gravityY = f(-9.81), k = f(0.016), drag = f(0.999), bounce = f(0.8);
  const gravityStepY = f(gravityY * k);
  for (let step = 0; step < 32; step++) {
    for (let i = 0; i < ProjectileCount; i++) {
      const at = i * 3;
      const vx = f(f(velocity[at] + 0) * drag);
      let vy = f(f(velocity[at + 1] + gravityStepY) * drag);
      const vz = f(f(velocity[at + 2] + 0) * drag);
      const px = f(position[at] + f(vx * k));
      let py = f(position[at + 1] + f(vy * k));
      const pz = f(position[at + 2] + f(vz * k));
      if (py < 0) {
        py = f(0 - py);
        vy = f(0 - f(vy * bounce));
        bounces[i]++;
      }
      position[at] = px; position[at + 1] = py; position[at + 2] = pz;
      velocity[at] = vx; velocity[at + 1] = vy; velocity[at + 2] = vz;
    }
  }
  return position[(ProjectileCount - 1) * 3];
}

// xorshift64*: состояние — две половины; ответ — старшие 32 бита произведения.
let high = 0, low = 0;
const MultiplierLow = 0x4F6CDD1D, MultiplierHigh = 0x2545F491;
function step() {
  // value ^= value >> 12
  low = (low ^ ((low >>> 12) | (high << 20))) >>> 0;
  high = (high ^ (high >>> 12)) >>> 0;
  // value ^= value << 25
  high = (high ^ ((high << 25) | (low >>> 7))) >>> 0;
  low = (low ^ (low << 25)) >>> 0;
  // value ^= value >> 27
  low = (low ^ ((low >>> 27) | (high << 5))) >>> 0;
  high = (high ^ (high >>> 27)) >>> 0;
}
function multiplyHigh32(a, b) {
  // Старшие 32 бита произведения двух 32-битных чисел (по 16 бит).
  const a0 = a & 0xFFFF, a1 = a >>> 16, b0 = b & 0xFFFF, b1 = b >>> 16;
  const middle = a1 * b0 + ((a0 * b0) >>> 16);
  const middle2 = a0 * b1 + (middle & 0xFFFF);
  return (a1 * b1 + Math.floor(middle / 65536) + Math.floor(middle2 / 65536)) >>> 0;
}
function nextHigh() {
  step();
  return (Math.imul(high, MultiplierLow) + Math.imul(low, MultiplierHigh) + multiplyHigh32(low, MultiplierLow)) >>> 0;
}
function nextLow() {
  step();
  return Math.imul(low, MultiplierLow) >>> 0;
}

function siftDown(values, start, end) {
  const placed = values[start];
  let hole = start;
  const lastWithTwo = (end - 1) >>> 1;
  while (hole < lastWithTwo) {
    let child = hole * 2 + 1;
    if (values[child] < values[child + 1]) child++;
    values[hole] = values[child];
    hole = child;
  }
  if (end % 2 === 0 && hole === (end - 2) >>> 1) {
    values[hole] = values[end - 1];
    hole = end - 1;
  }
  while (hole > start) {
    const parent = (hole - 1) >>> 1;
    if (!(values[parent] < placed)) break;
    values[hole] = values[parent];
    hole = parent;
  }
  values[hole] = placed;
}

function sort(values) {
  const count = values.length;
  if (count < 2) return;
  for (let start = count >>> 1; start > 0;) siftDown(values, --start, count);
  for (let end = count; end > 1;) {
    end--;
    const largest = values[0];
    values[0] = values[end];
    values[end] = largest;
    siftDown(values, 0, end);
  }
}

function sorting() {
  const numbers = new Uint32Array(100000);
  high = 0; low = 12345;
  for (let i = 0; i < numbers.length; i++) numbers[i] = nextHigh();
  sort(numbers);
  return numbers[50000];
}

const CrcTable = new Uint32Array(256);
for (let n = 0; n < 256; n++) {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? (0xEDB88320 ^ (c >>> 1)) >>> 0 : c >>> 1;
  CrcTable[n] = c;
}

function checksums() {
  const data = new Uint8Array(262144);
  high = 0; low = 7;
  for (let i = 0; i < data.length; i++) {
    const word = nextLow() & 15;
    data[i] = word < 3 ? 32 : 97 + word;
  }
  let a = 1, b = 0;
  for (let start = 0; start < data.length;) {
    const end = Math.min(start + 5552, data.length);
    for (let i = start; i < end; i++) {
      a += data[i];
      b += a;
    }
    a %= 65521;
    b %= 65521;
    start = end;
  }
  let crc = 0xFFFFFFFF;
  for (let i = 0; i < data.length; i++) crc = (CrcTable[(crc ^ data[i]) & 0xFF] ^ (crc >>> 8)) >>> 0;
  return ((((b << 16) | a) >>> 0) + ((crc ^ 0xFFFFFFFF) >>> 0)) % 4294967296;
}

function measure(name, run) {
  const times = [];
  let answer = 0;
  for (let i = 0; i < 20; i++) answer = run();
  const began = performance.now();
  while (times.length < 1000 && (times.length < 10 || performance.now() - began < 1000)) {
    const start = performance.now();
    answer = run();
    times.push(performance.now() - start);
  }
  times.sort((x, y) => x - y);
  console.log(`${name} ${times[0].toFixed(3)} ${times[times.length >> 1].toFixed(3)} ${answer}`);
}

const bits = new Uint32Array(new Float32Array(1).buffer);
measure("Mandelbrot", mandelbrot);
measure("Projectiles", () => { const view = new Float32Array(bits.buffer); view[0] = projectiles(); return bits[0]; });
measure("Sorting", sorting);
measure("Checksums", checksums);
