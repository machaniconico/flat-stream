import { expect, it } from "vitest";
import { nextPreviewFrameAt, previewFrameDelay, shouldFetchPreviewFrame } from "../components/CanvasStage";

it("uses the remaining 60 fps frame budget after rendering and decoding", () => {
  expect(previewFrameDelay(0)).toBeCloseTo(16.667);
  expect(previewFrameDelay(10)).toBeCloseTo(6.667);
  expect(previewFrameDelay(-1)).toBeCloseTo(16.667);
});

it("waits 0 ms when over budget and uses the full budget when timing is invalid", () => {
  expect(previewFrameDelay(15)).toBeCloseTo(1.667);
  expect(previewFrameDelay(1000 / 60)).toBe(0);
  expect(previewFrameDelay(25)).toBe(0);
  expect(previewFrameDelay(NaN)).toBe(1000 / 60);
  expect(previewFrameDelay(Infinity)).toBe(1000 / 60);
  expect(previewFrameDelay(-Infinity)).toBe(1000 / 60);
});

it("accepts early VSync callbacks without moving the 60 Hz phase", () => {
  let next = nextPreviewFrameAt(0, 0);
  for (const now of [15.5, 33, 48.5, 66, 82.5, 100]) {
    expect(shouldFetchPreviewFrame(now, next)).toBe(true);
    next = nextPreviewFrameAt(now, next);
  }
  expect(next).toBeCloseTo(7 * 1000 / 60);
});

it("skips the intermediate 120 Hz callback", () => {
  const next = nextPreviewFrameAt(0, 0);
  expect(shouldFetchPreviewFrame(8.3, next)).toBe(false);
  expect(shouldFetchPreviewFrame(16.6, next)).toBe(true);
});

it.each([120, 144])("fetches 60 frames in one second of %d Hz callbacks, plus the initial fetch", (hz) => {
  let next = nextPreviewFrameAt(0, 0);
  let count = 1;
  for (let frame = 1; frame <= hz; frame += 1) {
    const now = frame * 1000 / hz;
    if (!shouldFetchPreviewFrame(now, next)) continue;
    count += 1;
    next = nextPreviewFrameAt(now, next);
  }
  expect(count).toBe(61);
});

it("starts a fresh interval when late enough to miss the next slot", () => {
  const next = nextPreviewFrameAt(80, 1000 / 60);
  expect(next).toBeCloseTo(80 + 1000 / 60);
  expect(shouldFetchPreviewFrame(88.3, next)).toBe(false);
  expect(shouldFetchPreviewFrame(96.6, next)).toBe(true);
});
