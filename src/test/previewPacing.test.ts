import { expect, it } from "vitest";
import { previewFrameDelay } from "../components/CanvasStage";

it("uses the remaining 60 fps frame budget after rendering and decoding", () => {
  expect(previewFrameDelay(0)).toBeCloseTo(16.667);
  expect(previewFrameDelay(10)).toBeCloseTo(6.667);
  expect(previewFrameDelay(-1)).toBeCloseTo(16.667);
});

it("yields for at least 4 ms when the frame budget runs out or timing is invalid", () => {
  expect(previewFrameDelay(15)).toBe(4);
  expect(previewFrameDelay(1000 / 60)).toBe(4);
  expect(previewFrameDelay(25)).toBe(4);
  expect(previewFrameDelay(NaN)).toBe(4);
  expect(previewFrameDelay(Infinity)).toBe(4);
  expect(previewFrameDelay(-Infinity)).toBe(4);
});
