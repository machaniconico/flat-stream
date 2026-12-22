import qrcode from "qrcode-generator";

export const QR_TOO_LONG = "URL が長すぎて QR コードにできません。招待 URL をコピーして送ってください。";

export function qrPath(text: string): { size: number; path: string } {
  const bytes = new TextEncoder().encode(text);
  if (bytes.length > 997) throw Error(QR_TOO_LONG);
  const qr = qrcode(0, "M");
  // The encoder reads the low byte of each character in byte mode.
  qr.addData(String.fromCharCode(...bytes), "Byte");
  qr.make();
  const n = qr.getModuleCount();
  let path = "";
  for (let y = 0; y < n; y++) {
    for (let x = 0; x < n;) {
      if (!qr.isDark(y, x)) { x++; continue; }
      const start = x++;
      while (x < n && qr.isDark(y, x)) x++;
      path += `M${start + 4} ${y + 4}h${x - start}v1H${start + 4}Z`;
    }
  }
  return { size: n + 8, path };
}
