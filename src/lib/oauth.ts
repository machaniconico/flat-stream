import type { OAuthProvider, StreamPlatform } from "./types";

export function streamProvider(platform: StreamPlatform): OAuthProvider | null {
  if (platform === "youtube_shorts") return "youtube";
  return platform === "youtube" || platform === "twitch" ? platform : null;
}

const messages: Record<string, string> = {
  OAUTH_CLIENT_REQUIRED: "Client ID を保存してください。",
  OAUTH_CLIENT_INVALID: "Client ID、Secret、ポートの入力を確認してください。",
  OAUTH_CLIENT_LOCKED: "設定を変更するには連携を解除してください。",
  OAUTH_BUSY: "進行中の認可を完了するかキャンセルしてください。",
  OAUTH_ALREADY_CONNECTED: "すでに連携しています。",
  OAUTH_RNG: "安全に認可を開始できませんでした。",
  OAUTH_START: "認可を開始できません。ポートが使用中でないか確認してください。",
  OAUTH_BROWSER: "ブラウザを開けません。既定のブラウザを確認してください。",
  OAUTH_CANCELLED: "認可をキャンセルしました。",
  OAUTH_TIMEOUT: "認可の時間切れです。もう一度連携してください。",
  OAUTH_DENIED: "認可が拒否されました。ブラウザで権限を確認してください。",
  OAUTH_CALLBACK_FAILED: "ブラウザから認可を受け取れませんでした。",
  OAUTH_NETWORK: "認証サービスに接続できません。通信環境を確認してください。",
  OAUTH_HTTP: "認証サービスが要求を拒否しました。クライアント設定を確認してください。",
  OAUTH_RESPONSE: "認証サービスの応答を確認できませんでした。",
  OAUTH_SCOPE: "必要な権限がありません。再連携してください。",
  OAUTH_NO_CHANNEL: "YouTube チャンネルが見つかりません。",
  OAUTH_STORE: "認証情報を保存できません。保存先の権限を確認してください。",
  OAUTH_NOT_CONNECTED: "設定 > 外部連携 でアカウントを連携してください",
  OAUTH_REAUTH: "再ログインが必要です。",
  OAUTH_API_NETWORK: "配信サービスに接続できません。通信環境を確認してください。",
  OAUTH_API_HTTP: "配信サービスが要求を拒否しました。権限を確認してください。",
  OAUTH_API_RESPONSE: "配信サービスの応答を確認できませんでした。",
  OAUTH_NO_STREAM: "配信キーがありません。配信サービスで作成してください。",
  OAUTH_STREAM_NOT_FOUND: "選択した配信キーが見つかりません。再取得してください。",
  OAUTH_NO_BROADCAST: "チャットを利用できるライブ配信がありません。",
  OAUTH_TASK: "処理を開始できませんでした。もう一度お試しください。",
};

export function oauthError(error: unknown, secret = "") {
  const text = String(error);
  const code = /^(OAUTH_[A-Z_]+)(?=:|$)/.exec(text)?.[1];
  return (code && !(secret && text.includes(secret)) && messages[code])
    || "アカウント連携に失敗しました。設定を確認してください。";
}
