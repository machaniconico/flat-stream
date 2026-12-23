import { useEffect, useId, useRef, useState } from "react";
import { validPort } from "../lib/localSettings";
import { oauthError } from "../lib/oauth";
import type { OAuthAccountStatus, OAuthStatus } from "../lib/types";
import { useStudio } from "../store/studio";
import { PrivateInput } from "./PrivateInput";

const button = "btn pointer-coarse:min-h-11";
const field = "field min-w-0 pointer-coarse:min-h-11";

export function AccountLinks() {
  const api = useStudio((s) => s.api);
  const status = useStudio((s) => s.oauthStatus);
  const generation = useRef(0);
  const [failed, setFailed] = useState(false);
  const available = !!(api.getOauthStatus && api.setOauthClient && api.beginOauthLogin &&
    api.cancelOauthLogin && api.logoutOauth);

  const apply = (next: OAuthStatus) => {
    const current = useStudio.getState();
    if (current.api === api && next.revision >= (current.oauthStatus?.revision ?? 0)) {
      useStudio.setState({ oauthStatus: next });
      setFailed(false);
    }
  };
  useEffect(() => {
    if (!available) return;
    const poll = async () => {
      const request = ++generation.current;
      try {
        const next = await api.getOauthStatus!();
        if (request === generation.current) apply(next);
      } catch {
        if (request === generation.current) setFailed(true);
      }
    };
    void poll();
    const timer = window.setInterval(poll, 2000);
    return () => {
      generation.current++;
      window.clearInterval(timer);
    };
  }, [api, available]);

  return <section className="my-4 grid min-w-0 gap-3" aria-label="アカウント連携">
    <h3 className="font-semibold">アカウント連携</h3>
    {!available ? <p className="text-muted">デスクトップ版でのみ利用できます</p> : <>
      {failed && <p role="alert" className="text-rec">連携状態を確認できません。2 秒ごとに再試行します。</p>}
      {!status && !failed && <p role="status" aria-atomic="true">連携状態を確認中…</p>}
      {status?.accounts.map((account) => <Account key={account.provider} account={account}
        waiting={status.accounts.some((a) => a.phase === "pending")}
        update={(next) => { generation.current++; apply(next); }} />)}
    </>}
  </section>;
}

function Account({ account, waiting, update }: {
  account: OAuthAccountStatus;
  waiting: boolean;
  update: (status: OAuthStatus) => void;
}) {
  const api = useStudio((s) => s.api);
  const { provider, phase, clientSecretSet } = account;
  const twitch = provider === "twitch";
  const pending = phase === "pending";
  const linked = phase === "connected";
  const reauth = phase === "needsReauth";
  const [clientId, setId] = useState(account.clientId ?? "");
  const [secret, setSecret] = useState("");
  const [removeSecret, setRemoveSecret] = useState(false);
  const [port, setPort] = useState(String(account.redirectPort ?? ""));
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const reasonId = useId();
  const main = useRef<HTMLButtonElement>(null);
  const save = useRef<HTMLButtonElement>(null);
  const restore = useRef<"main" | "save" | null>(null);
  const invalidPort = twitch && (!/^\d+$/.test(port) || !validPort(Number(port)));
  const redirect = "http://localhost:" + Number(port);
  const changedId = clientId !== account.clientId;
  const hasSecret = clientSecretSet && !changedId;
  const reason = busy ? "処理中です。" : pending ? "ブラウザでの認可を完了するか、キャンセルしてください。"
    : waiting && !linked ? "もう一方のアカウントの認可を待っています。"
    : invalidPort ? "リダイレクトポートに 1024〜65535 の整数を入力してください。"
    : !clientId ? "Client ID を入力してください。"
    : !/^[A-Za-z0-9._-]{1,256}$/.test(clientId) ? "Client ID は半角英数字と . _ - のみ使用できます。"
    : secret && !/^[!-~]{1,512}$/.test(secret) ? "Secret は空白を含まない半角英数字・記号で入力してください。" : "";
  const message = error || (account.lastError && oauthError(account.lastError, secret));
  const state = pending ? "ブラウザで認可を待っています…" : linked ? "連携中: " + account.accountName
    : reauth ? "再ログインが必要です" : "未連携";

  useEffect(() => {
    if (busy || !restore.current) return;
    if (document.activeElement === document.body || document.activeElement === main.current) {
      (restore.current === "save" ? save : main).current?.focus();
    }
    if (!pending) restore.current = null;
  }, [busy, pending, linked, confirm]);

  const run = async (action: "save" | "login" | "cancel" | "logout") => {
    if (busy) return;
    restore.current = action === "save" ? "save" : "main";
    setBusy(true);
    setError("");
    setNotice("");
    try {
      if (action === "logout") update(await api.logoutOauth!(provider));
      else if (action === "cancel") update(await api.cancelOauthLogin!());
      else {
        const redirectPort = twitch ? Number(port) : account.redirectPort;
        if (action === "save" || changedId || secret || removeSecret || redirectPort !== account.redirectPort) {
          update(await api.setOauthClient!({
            provider, clientId, redirectPort, clientSecret: removeSecret ? "" : secret || null,
          }));
          setSecret("");
          setRemoveSecret(false);
          if (action === "save") setNotice("設定を保存しました。");
        }
        if (action === "login") update(await api.beginOauthLogin!(provider));
      }
    } catch (cause) {
      setError(oauthError(cause, secret));
      void useStudio.getState().refreshOauth();
    } finally {
      setConfirm(false);
      setBusy(false);
    }
  };
  const copy = async () => {
    setError("");
    try {
      await navigator.clipboard.writeText(redirect);
      setNotice("URL をコピーしました。");
    } catch {
      setError("コピーできません。表示された URL を選択してコピーしてください。");
    }
  };

  return <section aria-busy={pending || busy} className="grid min-w-0 gap-2 rounded-md bg-raised p-3 text-xs wrap-anywhere">
    <h4 className="text-sm font-semibold">{twitch ? "Twitch" : "YouTube Live"}</h4>
    <p role="status" aria-atomic="true" className={reauth ? "text-warn" : linked ? "text-live" : "text-muted"}>
      {state}{notice && !pending && " · " + notice}
    </p>
    <fieldset disabled={pending || busy} aria-describedby={reason ? reasonId : undefined}
      className="grid min-w-0 gap-2 sm:grid-cols-2">
      <label className="label min-w-0">Client ID
        <input className={field} value={clientId} maxLength={256} readOnly={linked} autoComplete="off"
          onChange={(e) => { setId(e.target.value); setRemoveSecret(false); setNotice(""); }} />
      </label>
      <label className="label min-w-0">Client Secret（任意）
        <PrivateInput className={field} type="password" value={secret} maxLength={512}
          readOnly={linked} disabled={removeSecret}
          placeholder={hasSecret ? "設定済み(変更する場合のみ入力)" : "任意"}
          onChange={(e) => { setSecret(e.target.value); setNotice(""); }} />
      </label>
      {hasSecret && !linked && <label className="flex items-center gap-2 sm:col-span-2 pointer-coarse:min-h-11">
        <input type="checkbox" checked={removeSecret} onChange={(e) => { setSecret(""); setRemoveSecret(e.target.checked); }} />
        保存時に Secret を削除する
      </label>}
      {twitch && <p className="text-muted sm:col-span-2">Public クライアントでは Secret を空欄にしてください。Confidential では入力が必要です。</p>}
      {twitch && <>
        <label className="label min-w-0">リダイレクトポート
          <input className={field} type="number" min={1024} max={65535} value={port}
            readOnly={linked} aria-invalid={!!port && invalidPort} aria-describedby={invalidPort ? reasonId : undefined}
            onChange={(e) => { setPort(e.target.value); setNotice(""); }} />
        </label>
        {!invalidPort && <div className="flex min-w-0 flex-wrap items-center gap-2">
          <span>登録する Redirect URL<br /><code className="select-text">{redirect}</code></span>
          <button className={button} type="button" onClick={() => void copy()}>コピー</button>
        </div>}
      </>}
    </fieldset>
    {reason && <p id={reasonId} className="text-muted">{reason}</p>}
    {message && <p role="alert" className="text-rec">{message}</p>}
    <div className="flex flex-wrap items-center justify-end gap-2">
      {confirm ? <>
        <span>このアカウントの連携を解除しますか？</span>
        <button type="button" className={button} disabled={busy} autoFocus
          onClick={() => { restore.current = "main"; setConfirm(false); }}>戻る</button>
        <button type="button" className={button + " !text-rec"} disabled={busy} onClick={() => void run("logout")}>解除する</button>
      </> : <>
        {!pending && !linked && <button ref={save} type="button" className={button}
          disabled={!!reason} aria-describedby={reason ? reasonId : undefined} onClick={() => void run("save")}>保存</button>}
        <button ref={main} type="button" className={button} disabled={busy || (!linked && !pending && !!reason)}
          aria-describedby={reason ? reasonId : undefined}
          onClick={() => linked ? setConfirm(true) : void run(pending ? "cancel" : "login")}>
          {linked ? "連携を解除" : pending ? "キャンセル" : reauth ? "再連携する" : "連携する"}
        </button>
      </>}
    </div>
  </section>;
}
