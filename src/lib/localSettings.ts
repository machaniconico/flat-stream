// Keep unsaved changes usable for this session if storage is blocked or full.
export function localSettings(key: string) {
  let fallback: string | undefined;
  return {
    read(): unknown {
      try {
        return JSON.parse(fallback ?? localStorage.getItem(key) ?? "null");
      } catch {
        return null;
      }
    },
    write(value: unknown): boolean {
      const json = JSON.stringify(value);
      try {
        localStorage.setItem(key, json);
        fallback = undefined;
        return true;
      } catch {
        fallback = json;
        return false;
      }
    },
  };
}

export const validPort = (port: number) => Number.isInteger(port) && port >= 1024 && port <= 65535;

export const textureSettings = localSettings("flat-stream.texture-share");
export const validTextureName = (name: string) =>
  name.length <= 64 && name.trim() === name && /[a-z0-9]/i.test(name) && /^[a-z0-9 _-]+$/i.test(name);
export function textureName() {
  const name = textureSettings.read();
  return typeof name === "string" && validTextureName(name) ? name : "Flat Stream";
}
