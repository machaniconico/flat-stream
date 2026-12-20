export const RELEASES_PAGE_URL = "https://github.com/machaniconico/flat-stream/releases";

export function safeReleaseUrl(url?: string | null): string {
  return url && /^https:\/\/github\.com\/machaniconico\/flat-stream\/releases(?:\/latest|\/tag\/[A-Za-z0-9._-]{1,64})?$/.test(url)
    ? url
    : RELEASES_PAGE_URL;
}

export function updateErrorMessage(error: unknown): string {
  const message = typeof error === "string" ? error : "";
  switch (message.match(/^(UPDATE_[A-Z_]+):/)?.[1]) {
    case "UPDATE_ON_AIR":
      return "出力中のためインストールを中止しました。配信・録画・リプレイ・仮想カメラを停止してください。";
    case "UPDATE_UNVERIFIED":
      return "検証情報がないためインストールできません。リリースページから入手してください。";
    case "UPDATE_NETWORK":
      return "アップデートサーバーに接続できませんでした。";
    case "UPDATE_HTTP": {
      const status = message.match(/\bHTTP (\d{3})\b/)?.[1];
      return status ? `アップデート情報を取得できませんでした（HTTP ${status}）。` : "アップデート情報を取得できませんでした。";
    }
    case "UPDATE_RESPONSE_INVALID":
      return "アップデート情報の形式が正しくありません。";
    case "UPDATE_ENDPOINT_INVALID":
      return "アップデートの確認先 URL が許可されていません。";
    case "UPDATE_NOT_CHECKED":
    case "UPDATE_VERSION_MISMATCH":
    case "UPDATE_NOT_AVAILABLE":
      return "アップデート情報が古くなっています。再確認してください。";
    case "UPDATE_OPEN_FAILED":
      return "リリースページを開けませんでした。";
    default:
      return "アップデート処理に失敗しました。";
  }
}
