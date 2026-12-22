// F4 QR 受け入れテスト QR-01〜QR-04(SPEC §4.4 / §9.4)。jsqr で独立に復号する。
import jsQR from "jsqr";
import { afterEach, expect, it, vi } from "vitest";
import { qrPath } from "../lib/qr";

const TOO_LONG = "URL が長すぎて QR コードにできません。招待 URL をコピーして送ってください。";
const TOKEN = "A".repeat(20) + "b".repeat(20) + "-_9";

afterEach(() => vi.unstubAllGlobals());

type Point = [number, number];

/** SVG path の直線コマンド(M L H V Z、大小)を多角形の列にする。 */
function polygons(path: string): Point[][] {
  const tokens = path.match(/[A-Za-z]|-?(?:\d+\.?\d*|\.\d+)/g) ?? [];
  const shapes: Point[][] = [];
  let current: Point[] = [];
  let x = 0;
  let y = 0;
  let startX = 0;
  let startY = 0;
  let command = "";
  let i = 0;
  const next = () => Number(tokens[i++]);
  const flush = () => {
    if (current.length > 1) shapes.push(current);
    current = [];
  };
  while (i < tokens.length) {
    if (/[A-Za-z]/.test(tokens[i]!)) command = tokens[i++]!;
    const relative = command === command.toLowerCase();
    const kind = command.toUpperCase();
    if (kind === "Z") {
      flush();
      x = startX;
      y = startY;
      continue;
    }
    if (kind === "M") {
      flush();
      const nx = next();
      const ny = next();
      x = relative ? x + nx : nx;
      y = relative ? y + ny : ny;
      startX = x;
      startY = y;
      current.push([x, y]);
      command = relative ? "l" : "L";
      continue;
    }
    if (current.length === 0) current.push([x, y]);
    if (kind === "H") {
      const n = next();
      x = relative ? x + n : n;
    } else if (kind === "V") {
      const n = next();
      y = relative ? y + n : n;
    } else if (kind === "L") {
      const nx = next();
      const ny = next();
      x = relative ? x + nx : nx;
      y = relative ? y + ny : ny;
    } else {
      throw Error(`unsupported path command ${command}`);
    }
    current.push([x, y]);
  }
  flush();
  return shapes;
}

/** 白地に黒で描いた RGBA ビットマップ(nonzero 塗り)。 */
function rasterize(size: number, path: string, scale = 8) {
  const width = size * scale;
  const data = new Uint8ClampedArray(width * width * 4).fill(255);
  const edges = polygons(path).flatMap((shape) =>
    shape.map((from, index) => [from, shape[(index + 1) % shape.length]!] as const));
  for (let row = 0; row < width; row += 1) {
    const y = (row + 0.5) / scale;
    const crossings = edges
      .filter(([[, ay], [, by]]) => ay !== by && y >= Math.min(ay, by) && y < Math.max(ay, by))
      .map(([[ax, ay], [bx, by]]) => ({ x: ax + ((y - ay) * (bx - ax)) / (by - ay), turn: by > ay ? 1 : -1 }))
      .sort((a, b) => a.x - b.x);
    let winding = 0;
    for (let i = 0; i < crossings.length - 1; i += 1) {
      winding += crossings[i]!.turn;
      if (winding === 0) continue;
      const from = Math.round(crossings[i]!.x * scale);
      const to = Math.round(crossings[i + 1]!.x * scale);
      for (let column = from; column < to; column += 1) data.fill(0, (row * width + column) * 4, (row * width + column) * 4 + 3);
    }
  }
  return { data, width };
}

function decode(text: string): string | undefined {
  const { size, path } = qrPath(text);
  const { data, width } = rasterize(size, path);
  return jsQR(data, width, width)?.data;
}

it("独立したデコーダーで元の URL に戻る", () => {
  const named = new URL("https://demo.test/app");
  named.searchParams.set("guest", "room-abc");
  named.searchParams.set("name", "山田 太郎😀&猫");
  const urls = [
    "https://demo.test/?guest=a",
    `https://demo.test/app?guest=room-abc&name=Alice&quality=hd&mode=camera#signal=${encodeURIComponent("https://relay.example/base")}&token=${TOKEN}`,
    named.href,
  ];
  expect(named.href).toContain("%E5%B1%B1");
  for (const url of urls) expect(decode(url)).toBe(url);
});

it("997 byte を受け入れ 998 byte を固定文言で拒否する", () => {
  const head = "https://demo.test/secret-path?q=";
  const max = head + "a".repeat(997 - head.length);
  expect(max).toHaveLength(997);
  // version 25 = 117 モジュール + 余白 4 × 2
  expect(qrPath(max).size).toBe(125);
  expect(decode(max)).toBe(max);

  const over = `${max}a`;
  let message = "";
  try {
    qrPath(over);
  } catch (error) {
    message = (error as Error).message;
  }
  expect(message).toBe(TOO_LONG);
  expect(message).not.toContain("secret-path");
  // 文字数ではなく UTF-8 byte で数える。
  expect(() => qrPath("あ".repeat(333))).toThrow(TOO_LONG);
});

it("四辺に 4 モジュールの余白がある", () => {
  for (const text of ["https://demo.test/?guest=a", `https://demo.test/?t=${TOKEN.repeat(5)}`]) {
    const { size, path } = qrPath(text);
    expect((size - 8 - 21) % 4).toBe(0);
    const points = polygons(path).flat();
    const xs = points.map(([x]) => x);
    const ys = points.map(([, y]) => y);
    // finder pattern は左上・右上・左下に接するので、最小と最大がちょうど余白の内側になる。
    expect(Math.min(...xs)).toBe(4);
    expect(Math.min(...ys)).toBe(4);
    expect(Math.max(...xs)).toBe(size - 4);
    expect(Math.max(...ys)).toBe(size - 4);
  }
});

it("生成中に外部通信しない", () => {
  const fetchSpy = vi.fn();
  const xhr = vi.fn();
  vi.stubGlobal("fetch", fetchSpy);
  vi.stubGlobal("XMLHttpRequest", class { constructor() { xhr(); } });
  expect(qrPath(`https://demo.test/#token=${TOKEN}`).path.length).toBeGreaterThan(0);
  expect(fetchSpy).toHaveBeenCalledTimes(0);
  expect(xhr).toHaveBeenCalledTimes(0);
});
