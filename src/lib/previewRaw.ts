import type { SmartZoomConfig } from "./types";

const HEADER_LEN = 36;
const MAX_EDGE = 960;

export function decodePreviewRaw(buffer: ArrayBuffer) {
  if (buffer.byteLength < HEADER_LEN) throw new Error("Invalid raw preview header length");

  const header = new DataView(buffer);
  const flags = header.getUint8(5);
  const hasZoom = (flags & 4) !== 0;
  const zoomEnabled = (flags & 8) !== 0;
  if (header.getUint32(0) !== 0x46535052 || header.getUint8(4) !== 1 ||
      header.getUint16(6, true) !== HEADER_LEN || (flags & 0xf0) !== 0 ||
      (zoomEnabled && !hasZoom)) {
    throw new Error("Invalid raw preview header");
  }

  const width = header.getUint32(8, true);
  const height = header.getUint32(12, true);
  const payloadLen = header.getUint32(16, true);
  if (width < 1 || width > MAX_EDGE || height < 1 || height > MAX_EDGE ||
      payloadLen !== width * height * 4 || buffer.byteLength !== HEADER_LEN + payloadLen) {
    throw new Error("Invalid raw preview dimensions or payload length");
  }

  const scale = header.getFloat32(20, true);
  const focus_x = header.getFloat32(24, true);
  const focus_y = header.getFloat32(28, true);
  const smoothing = header.getFloat32(32, true);
  let zoom: SmartZoomConfig | null = null;
  if (hasZoom) {
    if (!(scale >= 1 && scale <= 3 && focus_x >= 0 && focus_x <= 1 &&
          focus_y >= 0 && focus_y <= 1 && smoothing >= Math.fround(0.05) && smoothing <= 1)) {
      throw new Error("Invalid raw preview zoom override");
    }
    zoom = { enabled: zoomEnabled, scale, focus_x, focus_y, smoothing };
  } else if (scale !== 0 || focus_x !== 0 || focus_y !== 0 || smoothing !== 0) {
    throw new Error("Unexpected raw preview zoom override");
  }

  return {
    image: new ImageData(new Uint8ClampedArray(buffer, HEADER_LEN, payloadLen), width, height),
    interpolating: (flags & 1) !== 0,
    masked: (flags & 2) !== 0,
    zoom,
  };
}
