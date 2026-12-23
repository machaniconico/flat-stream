// F1 OAuth 連携 UI の独立受け入れテスト(SPEC §7.2 AC-81〜AC-100)。
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { StreamModal } from "../components/Modals";
import { createBrowserApi } from "../lib/browserEngine";
import type { StreamTarget } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

type Provider = "youtube" | "twitch";
type Phase = "disconnected" | "pending" | "connected" | "needsReauth";

interface Account {
  provider: Provider;
  phase: Phase;
  clientId: string | null;
  clientSecretSet: boolean;
  redirectPort: number | null;
  accountId: string | null;
  accountName: string | null;
  scopes: string[];
  lastError: string | null;
}

interface Status {
  accounts: Account[];
  revision: number;
}

interface StreamKey {
  provider: Provider;
  platform: StreamTarget["platform"];
  urlBase: string;
  streamKey: string;
  streamId: string | null;
  title: string | null;
  alternatives: { id: string; title: string }[];
}

const SECRET = "SENTINEL_CLIENT_SECRET";
const KEY = "SENTINEL_STREAM_KEY";
const NEW_URL = "rtmps://a.rtmps.youtube.com/live2";
const OLD_URL = "rtmp://a.rtmp.youtube.com/live2";
const FALLBACK = "アカウント連携に失敗しました。設定を確認してください。";

const account = (provider: Provider, patch: Partial<Account> = {}): Account => ({
  provider,
  phase: "disconnected",
  clientId: null,
  clientSecretSet: false,
  redirectPort: null,
  accountId: null,
  accountName: null,
  scopes: [],
  lastError: null,
  ...patch,
});

const ready: Partial<Account> = { clientId: "client-1", redirectPort: 4455 };
const linked = (accountName: string): Partial<Account> => ({
  ...ready,
  phase: "connected",
  accountId: "id-1",
  accountName,
});

const streamKey = (patch: Partial<StreamKey> = {}): StreamKey => ({
  provider: "youtube",
  platform: "youtube",
  urlBase: NEW_URL,
  streamKey: KEY,
  streamId: "s1",
  title: "メイン配信",
  alternatives: [],
  ...patch,
});

function oauthApi(initial: Partial<Record<Provider, Partial<Account>>> = {}) {
  let current: Status = {
    accounts: [account("youtube", initial.youtube), account("twitch", initial.twitch)],
    revision: 1,
  };
  const snapshot = () => structuredClone(current);
  const update = (provider: Provider, patch: Partial<Account>) => {
    current = {
      accounts: current.accounts.map((a) => (a.provider === provider ? { ...a, ...patch } : a)),
      revision: current.revision + 1,
    };
    return snapshot();
  };
  const getOauthStatus = vi.fn(async (): Promise<Status> => snapshot());
  const setOauthClient = vi.fn(
    async (config: { provider: Provider; clientId: string; clientSecret?: string | null; redirectPort?: number | null }) =>
      update(config.provider, {
        clientId: config.clientId,
        clientSecretSet: Boolean(config.clientSecret),
        redirectPort: config.redirectPort ?? null,
      }),
  );
  const beginOauthLogin = vi.fn(async (provider: Provider) => update(provider, { phase: "pending" }));
  const cancelOauthLogin = vi.fn(async () => {
    for (const a of current.accounts) {
      if (a.phase === "pending") update(a.provider, { phase: "disconnected" });
    }
    return snapshot();
  });
  const logoutOauth = vi.fn(async (provider: Provider) =>
    update(provider, { phase: "disconnected", accountId: null, accountName: null }),
  );
  const fetchOauthStreamKey = vi.fn(async (_provider: Provider, _streamId?: string | null) => streamKey());
  const chatStatus = (platform: Provider) => ({
    connected: true,
    platform,
    target: "target",
    receivedCount: 0,
    lastError: null,
  });
  const connectChatWithOauth = vi.fn(async (provider: Provider) => chatStatus(provider));
  const connectChat = vi.fn(async (config: { platform: Provider }) => chatStatus(config.platform));
  const api = {
    ...createBrowserApi(),
    backend: "tauri" as const,
    getOauthStatus,
    setOauthClient,
    beginOauthLogin,
    cancelOauthLogin,
    logoutOauth,
    fetchOauthStreamKey,
    connectChatWithOauth,
    connectChat,
  };
  return {
    api,
    update,
    snapshot,
    getOauthStatus,
    setOauthClient,
    beginOauthLogin,
    cancelOauthLogin,
    logoutOauth,
    fetchOauthStreamKey,
    connectChatWithOauth,
    connectChat,
  };
}

type Api = Parameters<typeof resetStudio>[0];
type User = ReturnType<typeof userEvent.setup>;

// 実装前は存在しないストア API を呼ぶ。
const refreshOauth = () =>
  act(async () => {
    await (useStudio.getState() as unknown as { refreshOauth: () => Promise<unknown> }).refreshOauth();
  });

async function renderApp(api: Api) {
  await resetStudio(api);
  const user = userEvent.setup();
  const view = render(<App />);
  await screen.findByRole("button", { name: "ゲーム配信" });
  return { user, view };
}

async function openIntegration(user: User) {
  await user.click(screen.getByRole("button", { name: "設定" }));
  const dialog = within(screen.getByRole("dialog", { name: "設定" }));
  await user.click(dialog.getByRole("button", { name: "外部連携" }));
  return dialog;
}

async function openAccounts(api: Api) {
  const { user, view } = await renderApp(api);
  const dialog = await openIntegration(user);
  await dialog.findByRole("heading", { name: /アカウント連携/ });
  return { user, view, dialog };
}

/** 見出しから、role="status" を含む最小の祖先(カード)を返す。 */
function cardElement(name: "YouTube" | "Twitch"): HTMLElement {
  let element: HTMLElement | null = screen.getByRole("heading", { name: new RegExp(name) });
  while (element && !within(element).queryByRole("status")) element = element.parentElement;
  expect(element, `${name} のカード`).not.toBeNull();
  return element!;
}
const card = (name: "YouTube" | "Twitch") => within(cardElement(name));
const statusText = (name: "YouTube" | "Twitch") =>
  card(name)
    .getAllByRole("status")
    .map((node) => node.textContent)
    .join(" ");
const input = (name: "YouTube" | "Twitch", label: RegExp) =>
  card(name).getByLabelText(label, { selector: "input" }) as HTMLInputElement;
const button = (name: "YouTube" | "Twitch", label: string | RegExp) =>
  card(name).getByRole("button", { name: label }) as HTMLButtonElement;

const describedText = (element: HTMLElement) =>
  (element.getAttribute("aria-describedby") ?? "")
    .split(/\s+/)
    .filter(Boolean)
    .map((id) => document.getElementById(id)?.textContent ?? "")
    .join(" ")
    .trim();

/** 「連携を解除」を押し、確認操作まで行う。確認前に実行されないことも検査する。 */
async function logoutWithConfirm(user: User, logout: unknown) {
  const names = /解除|確定|はい|OK/;
  const before = screen.getAllByRole("button", { name: names });
  await user.click(button("YouTube", "連携を解除"));
  expect(logout).not.toHaveBeenCalled();
  const after = screen.getAllByRole("button", { name: names });
  const confirm =
    after.find((element) => !before.includes(element)) ??
    after.find((element) => /確定|実行|解除する|はい|OK/.test(element.textContent ?? "")) ??
    after[0]!;
  await user.click(confirm);
}

const target = (platform: StreamTarget["platform"]): StreamTarget => ({
  id: "t1",
  platform,
  name: "Target 1",
  url_base: OLD_URL,
  orientation: platform === "youtube_shorts" ? "portrait" : "landscape",
  enabled: true,
});

async function openStreamForm(api: Api, platform: StreamTarget["platform"], secret?: string) {
  await resetStudio(api);
  expect(await useStudio.getState().saveStreamTargets([target(platform)])).toBeNull();
  if (secret) useStudio.getState().setStreamSecret("t1", secret);
  await refreshOauth();
  const user = userEvent.setup();
  render(<StreamModal onClose={vi.fn()} />);
  return user;
}

const row = () => within(screen.getByRole("list", { name: "配信ターゲット" })).getByRole("group", { name: "ターゲット 1" });
const keyField = () => within(row()).getByLabelText(/^ストリームキー/) as HTMLInputElement;
const urlField = () => within(row()).getByLabelText("サーバー URL") as HTMLInputElement;
const fetchButton = () =>
  within(row()).getByRole("button", { name: /連携アカウントからキーを取得/ }) as HTMLButtonElement;
const secretOf = () => useStudio.getState().streamSecrets.t1;

async function openChat(api: Api) {
  const { user } = await renderApp(api);
  await refreshOauth();
  await user.click(screen.getByRole("tab", { name: "コックピット" }));
  await user.click(screen.getByRole("button", { name: "ライブチャット" }));
  return user;
}

const storageEntries = () =>
  Object.keys(localStorage)
    .sort()
    .map((key) => [key, localStorage.getItem(key) ?? ""] as const);

const sleep = (ms: number) => act(() => new Promise<void>((resolve) => setTimeout(resolve, ms)));

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("F1 OAuth 連携 UI", () => {
  it("外部連携タブに YouTube と Twitch の連携カードを表示する", async () => {
    const fake = oauthApi();
    await openAccounts(fake.api);
    await waitFor(() => expect(statusText("YouTube")).toContain("未連携"));
    expect(statusText("Twitch")).toContain("未連携");
    for (const name of ["YouTube", "Twitch"] as const) {
      expect(input(name, /Client ID/)).toBeEnabled();
      expect(input(name, /Client Secret/)).toBeEnabled();
      expect(button(name, "保存")).toBeInTheDocument();
      expect(button(name, "連携する")).toBeInTheDocument();
      expect(card(name).getAllByRole("status")[0]).toHaveAttribute("aria-atomic", "true");
    }
    expect(input("Twitch", /ポート/)).toBeInTheDocument();
    expect(card("YouTube").queryByLabelText(/ポート/, { selector: "input" })).toBeNull();
  });

  it("Client 設定を保存し Secret を状態から復元しない", async () => {
    const fake = oauthApi();
    const { user, view } = await openAccounts(fake.api);
    await waitFor(() => expect(statusText("YouTube")).toContain("未連携"));
    await user.type(input("YouTube", /Client ID/), "client-1");
    await user.type(input("YouTube", /Client Secret/), SECRET);
    await user.click(button("YouTube", "保存"));
    await waitFor(() => expect(fake.setOauthClient).toHaveBeenCalledTimes(1));
    expect(fake.setOauthClient.mock.calls[0]![0]).toMatchObject({
      provider: "youtube",
      clientId: "client-1",
      clientSecret: SECRET,
    });

    // 再描画(アンマウントして開き直す)後も Secret は復元されない。
    view.unmount();
    render(<App />);
    await screen.findByRole("button", { name: "ゲーム配信" });
    await openIntegration(user);
    await waitFor(() => expect(input("YouTube", /Client ID/).value).toBe("client-1"));
    const secret = input("YouTube", /Client Secret/);
    expect(secret.value).toBe("");
    expect(secret.placeholder).toMatch(/設定済み.変更する場合のみ入力./);
    expect(secret).toHaveAttribute("type", "password");
  });

  it("Twitch はポート未入力や範囲外では連携できない", async () => {
    const fake = oauthApi({ twitch: { clientId: "client-1" } });
    const { user } = await openAccounts(fake.api);
    await waitFor(() => expect(input("Twitch", /Client ID/).value).toBe("client-1"));
    const connect = () => button("Twitch", "連携する");
    expect(connect()).toBeDisabled();
    expect(describedText(connect())).not.toBe("");

    for (const port of ["80", "1023", "65536"]) {
      await user.clear(input("Twitch", /ポート/));
      await user.type(input("Twitch", /ポート/), port);
      expect(connect(), port).toBeDisabled();
      expect(describedText(connect()), port).not.toBe("");
    }
    await user.clear(input("Twitch", /ポート/));
    await user.type(input("Twitch", /ポート/), "4455");
    expect(connect()).toBeEnabled();
    expect(cardElement("Twitch").textContent).toContain("http://localhost:4455");
    expect(button("Twitch", /コピー/)).toBeInTheDocument();
    expect(fake.beginOauthLogin).not.toHaveBeenCalled();
  });

  it("連携開始で待機表示になりキャンセルできる", async () => {
    const fake = oauthApi({ youtube: ready });
    const { user } = await openAccounts(fake.api);
    await waitFor(() => expect(button("YouTube", "連携する")).toBeEnabled());
    await user.click(button("YouTube", "連携する"));
    expect(fake.beginOauthLogin).toHaveBeenCalledWith("youtube");
    await waitFor(() => expect(statusText("YouTube")).toContain("ブラウザで認可を待っています"));
    const busy = document.querySelector('[aria-busy="true"]');
    expect(busy?.textContent).toContain("ブラウザで認可を待っています");

    await user.click(button("YouTube", "キャンセル"));
    expect(fake.cancelOauthLogin).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(statusText("YouTube")).toContain("未連携"));
    await waitFor(() => expect(button("YouTube", "連携する")).toHaveFocus());
    expect(document.querySelector('[aria-busy="true"]')).toBeNull();
  });

  it("待機中は他プロバイダーの連携を開始できない", async () => {
    const fake = oauthApi({ youtube: ready, twitch: ready });
    const { user } = await openAccounts(fake.api);
    await waitFor(() => expect(button("Twitch", "連携する")).toBeEnabled());
    await user.click(button("YouTube", "連携する"));
    await waitFor(() => expect(button("Twitch", "連携する")).toBeDisabled());
    await user.click(button("Twitch", "連携する"));
    expect(fake.beginOauthLogin).toHaveBeenCalledTimes(1);
    const clientId = card("YouTube").queryByLabelText(/Client ID/, { selector: "input" });
    if (clientId) {
      expect(clientId.matches(":disabled") || clientId.hasAttribute("readonly")).toBe(true);
    }
  });

  it("ポーリングで連携完了を反映し古い応答を捨てる", async () => {
    const fake = oauthApi({ youtube: ready });
    const { user } = await openAccounts(fake.api);
    await waitFor(() => expect(button("YouTube", "連携する")).toBeEnabled());
    await user.click(button("YouTube", "連携する"));
    await waitFor(() => expect(statusText("YouTube")).toContain("ブラウザで認可を待っています"));
    fake.update("youtube", { phase: "connected", accountName: "My Channel", accountId: "id-1" });
    await waitFor(() => expect(statusText("YouTube")).toContain("連携中: My Channel"), { timeout: 4000 });

    const stale = fake.snapshot();
    let release: (() => void) | undefined;
    fake.getOauthStatus.mockImplementationOnce(
      () =>
        new Promise<Status>((resolve) => {
          release = () => resolve(stale);
        }),
    );
    await waitFor(() => expect(release).toBeDefined(), { timeout: 4000 });
    await logoutWithConfirm(user, fake.logoutOauth);
    await waitFor(() => expect(statusText("YouTube")).toContain("未連携"));
    await act(async () => {
      release!();
      await Promise.resolve();
    });
    expect(statusText("YouTube")).toContain("未連携");
    expect(statusText("YouTube")).not.toContain("連携中");
  }, 15000);

  it("連携解除は確認後に一度だけ実行する", async () => {
    const fake = oauthApi({ youtube: linked("My Channel") });
    const { user } = await openAccounts(fake.api);
    await waitFor(() => expect(statusText("YouTube")).toContain("連携中: My Channel"));
    const clientId = input("YouTube", /Client ID/);
    expect(clientId.matches(":disabled") || clientId.readOnly).toBe(true);
    await logoutWithConfirm(user, fake.logoutOauth);
    await waitFor(() => expect(statusText("YouTube")).toContain("未連携"));
    expect(fake.logoutOauth).toHaveBeenCalledTimes(1);
    expect(fake.logoutOauth).toHaveBeenCalledWith("youtube");
  });

  it("再ログインが必要な状態を警告表示する", async () => {
    const fake = oauthApi({ youtube: { ...ready, phase: "needsReauth" } });
    const { user } = await openAccounts(fake.api);
    await waitFor(() => expect(cardElement("YouTube").textContent).toContain("再ログインが必要です"));
    await user.click(button("YouTube", "再連携する"));
    expect(fake.beginOauthLogin).toHaveBeenCalledWith("youtube");
  });

  it("エラーコードを日本語に変換し秘密を含む文言を固定文言に置き換える", async () => {
    const fake = oauthApi({
      youtube: { ...ready, lastError: "OAUTH_DENIED: authorization was denied" },
      twitch: { lastError: "OAUTH_SOMETHING_NEW: unexpected" },
    });
    const { user } = await openAccounts(fake.api);
    const known = await waitFor(() => card("YouTube").getByRole("alert"));
    expect(known.textContent).toMatch(/[ぁ-んァ-ヶ一-龠]/);
    expect(known.textContent).not.toContain("authorization was denied");
    expect(known.textContent).not.toContain(FALLBACK);
    expect(card("Twitch").getByRole("alert")).toHaveTextContent(FALLBACK);
    expect(card("Twitch").getByRole("alert").textContent).not.toContain("unexpected");

    fake.setOauthClient.mockRejectedValueOnce(`OAUTH_CLIENT_INVALID: bad secret ${SECRET}`);
    await user.type(input("Twitch", /Client ID/), "client-2");
    await user.type(input("Twitch", /Client Secret/), SECRET);
    await user.type(input("Twitch", /ポート/), "4455");
    await user.click(button("Twitch", "保存"));
    await waitFor(() => expect(fake.setOauthClient).toHaveBeenCalled());
    await waitFor(() => expect(card("Twitch").getByRole("alert")).toHaveTextContent(FALLBACK));
    expect(document.body.textContent).not.toContain(SECRET);
  });

  it("localStorage に何も書き込まない", async () => {
    const fake = oauthApi({ twitch: ready });
    const { user } = await openAccounts(fake.api);
    await waitFor(() => expect(button("Twitch", "連携する")).toBeEnabled());
    const before = storageEntries().map(([key]) => key);

    await user.type(input("YouTube", /Client ID/), "client-1");
    await user.type(input("YouTube", /Client Secret/), SECRET);
    await user.click(button("YouTube", "保存"));
    await waitFor(() => expect(fake.setOauthClient).toHaveBeenCalled());
    await waitFor(() => expect(button("YouTube", "連携する")).toBeEnabled());
    await user.click(button("YouTube", "連携する"));
    await user.click(await waitFor(() => button("YouTube", "キャンセル")));
    await waitFor(() => expect(fake.cancelOauthLogin).toHaveBeenCalled());

    const after = storageEntries();
    expect(after.map(([key]) => key)).toEqual(before);
    for (const [, value] of after) {
      expect(value).not.toContain(SECRET);
      expect(value).not.toContain(KEY);
      expect(value).not.toContain("client-1");
    }
  });

  it("ブラウザ版ではデスクトップ専用の案内だけを表示する", async () => {
    const { user } = await renderApp(createBrowserApi());
    const dialog = await openIntegration(user);
    expect(await dialog.findByRole("heading", { name: /アカウント連携/ })).toBeInTheDocument();
    expect(dialog.getAllByText(/デスクトップ版でのみ利用できます/).length).toBeGreaterThan(0);
    expect(dialog.queryByLabelText(/Client ID/)).toBeNull();
    expect(dialog.queryByLabelText(/Client Secret/)).toBeNull();
    expect(dialog.queryByRole("button", { name: /^(連携する|再連携する|連携を解除)$/ })).toBeNull();
  });

  it("unmount でポーリングを止める", async () => {
    const fake = oauthApi();
    const { view } = await openAccounts(fake.api);
    await waitFor(() => expect(fake.getOauthStatus.mock.calls.length).toBeGreaterThanOrEqual(2), {
      timeout: 5000,
    });
    view.unmount();
    fake.getOauthStatus.mockClear();
    await sleep(4500);
    expect(fake.getOauthStatus).not.toHaveBeenCalled();
  }, 15000);

  it("配信先フォームで連携アカウントからキーを取得できる", async () => {
    const fake = oauthApi({ youtube: linked("My Channel") });
    const user = await openStreamForm(fake.api, "youtube");
    await user.click(fetchButton());
    await waitFor(() => expect(secretOf()).toBe(KEY));
    expect(fake.fetchOauthStreamKey).toHaveBeenCalledWith("youtube", null);
    await waitFor(() => expect(urlField().value).toBe(NEW_URL));
    const announce = await screen.findByText(/配信キーを取得しました/);
    expect(announce.closest('[aria-live="polite"], [role="status"]')).not.toBeNull();
  });

  it("取得したキーを DOM テキストやトーストに出さない", async () => {
    const spies = (["log", "info", "warn", "error", "debug"] as const).map((name) =>
      vi.spyOn(console, name),
    );
    const fake = oauthApi({ youtube: linked("My Channel") });
    const user = await openStreamForm(fake.api, "youtube");
    await user.click(fetchButton());
    await waitFor(() => expect(secretOf()).toBe(KEY));
    await screen.findByText(/配信キーを取得しました/);
    expect(document.body.textContent).not.toContain(KEY);
    expect(JSON.stringify((useStudio.getState() as unknown as { toasts: unknown }).toasts ?? [])).not.toContain(KEY);
    for (const spy of spies) {
      expect(spy.mock.calls.flat().map(String).join(" ")).not.toContain(KEY);
      expect(JSON.stringify(spy.mock.calls)).not.toContain(KEY);
    }
    for (const element of Array.from(document.querySelectorAll("*"))) {
      for (const name of ["title", "aria-label", "aria-description", "placeholder"]) {
        expect(element.getAttribute(name) ?? "").not.toContain(KEY);
      }
    }
    expect(keyField()).toHaveAttribute("type", "password");
  });

  it("youtube_shorts は YouTube アカウントで取得する", async () => {
    const fake = oauthApi({ youtube: linked("My Channel") });
    const user = await openStreamForm(fake.api, "youtube_shorts");
    await user.click(fetchButton());
    await waitFor(() => expect(secretOf()).toBe(KEY));
    expect(fake.fetchOauthStreamKey).toHaveBeenCalledWith("youtube", null);
  });

  it("未連携や配信中は取得ボタンが無効で理由を示す", async () => {
    const unlinked = oauthApi();
    await openStreamForm(unlinked.api, "youtube");
    expect(fetchButton()).toBeDisabled();
    expect(describedText(fetchButton())).toContain("設定 > 外部連携 でアカウントを連携してください");

    cleanup();
    localStorage.clear();
    const fake = oauthApi({ youtube: linked("My Channel") });
    const user = await openStreamForm(fake.api, "youtube", "live-key");
    expect(fetchButton()).toBeEnabled();
    await user.click(screen.getByRole("button", { name: "同時配信を開始する" }));
    await act(async () => {
      await useStudio.getState().pollOutput();
    });
    await waitFor(() => expect(fetchButton()).toBeDisabled());
    expect(describedText(fetchButton())).not.toBe("");
    expect(fake.fetchOauthStreamKey).not.toHaveBeenCalled();
    await act(async () => {
      await useStudio.getState().stopStreaming();
    });
  });

  it("複数候補から選び直すと streamId 付きで再取得する", async () => {
    const fake = oauthApi({ youtube: linked("My Channel") });
    fake.fetchOauthStreamKey.mockImplementation(async (_provider, streamId) =>
      streamKey(
        streamId === "s2"
          ? { streamKey: "SECOND_KEY", streamId: "s2", alternatives: [{ id: "s1", title: "メイン配信" }] }
          : { alternatives: [{ id: "s2", title: "サブ配信" }] },
      ),
    );
    const user = await openStreamForm(fake.api, "youtube");
    await user.click(fetchButton());
    const select = await within(row()).findByLabelText(/別の配信キーを選ぶ/);
    await user.selectOptions(select, within(select).getByRole("option", { name: /サブ配信/ }));
    await waitFor(() => expect(secretOf()).toBe("SECOND_KEY"));
    expect(fake.fetchOauthStreamKey).toHaveBeenCalledTimes(2);
    expect(fake.fetchOauthStreamKey.mock.calls[1]).toEqual(["youtube", "s2"]);
    expect(document.body.textContent).not.toContain("SECOND_KEY");
  });

  it("取得失敗時は既存のキーと URL を変えない", async () => {
    const fake = oauthApi({ youtube: linked("My Channel") });
    fake.fetchOauthStreamKey.mockRejectedValue("OAUTH_NO_STREAM: no live stream");
    const user = await openStreamForm(fake.api, "youtube", "OLD_KEY");
    await user.click(fetchButton());
    const alert = await within(row()).findByRole("alert");
    expect(alert.textContent).toMatch(/[ぁ-んァ-ヶ一-龠]/);
    expect(alert.textContent).not.toContain("no live stream");
    expect(secretOf()).toBe("OLD_KEY");
    expect(keyField().value).toBe("OLD_KEY");
    expect(urlField().value).toBe(OLD_URL);
  });

  it("ライブチャットで連携アカウントを使うと API キー欄を出さず OAuth 接続する", async () => {
    const fake = oauthApi({ youtube: linked("My Channel"), twitch: linked("streamer_login") });
    const user = await openChat(fake.api);
    expect(screen.getByRole("checkbox", { name: /連携アカウントを使う/ })).toBeChecked();
    const channel = screen.getByLabelText("チャンネル名") as HTMLInputElement;
    expect(channel.value).toBe("streamer_login");
    expect(channel).toHaveAttribute("readonly");

    await user.click(screen.getByRole("button", { name: "YouTube" }));
    expect(screen.getByRole("checkbox", { name: /連携アカウントを使う/ })).toBeChecked();
    expect(screen.queryByLabelText("YouTube API キー")).toBeNull();
    expect(screen.queryByLabelText("動画 ID または Chat ID")).toBeNull();
    await user.click(screen.getByRole("button", { name: "チャットに接続" }));
    await waitFor(() => expect(fake.connectChatWithOauth).toHaveBeenCalledWith("youtube"));
    expect(fake.connectChat).not.toHaveBeenCalled();
  });

  it("連携アカウントを使わない場合は従来どおり接続する", async () => {
    const connect = async (user: User) => {
      await user.type(screen.getByLabelText("動画 ID または Chat ID"), "dQw4w9WgXcQ");
      await user.type(screen.getByLabelText("YouTube API キー"), "manual-api-key");
      await user.click(screen.getByRole("button", { name: "チャットに接続" }));
    };

    const unlinked = oauthApi();
    let user = await openChat(unlinked.api);
    await user.click(screen.getByRole("button", { name: "YouTube" }));
    expect(screen.queryByRole("checkbox", { name: /連携アカウントを使う/ })).toBeNull();
    await connect(user);
    await waitFor(() => expect(unlinked.connectChat).toHaveBeenCalledTimes(1));

    cleanup();
    localStorage.clear();
    const fake = oauthApi({ youtube: linked("My Channel") });
    user = await openChat(fake.api);
    await user.click(screen.getByRole("button", { name: "YouTube" }));
    await user.click(screen.getByRole("checkbox", { name: /連携アカウントを使う/ }));
    await connect(user);
    await waitFor(() => expect(fake.connectChat).toHaveBeenCalledTimes(1));
    expect(fake.connectChat.mock.calls[0]).toEqual(unlinked.connectChat.mock.calls[0]);
    expect(fake.connectChat.mock.calls[0]![0]).toMatchObject({
      platform: "youtube",
      target: "dQw4w9WgXcQ",
      apiKey: "manual-api-key",
    });
    expect(fake.connectChatWithOauth).not.toHaveBeenCalled();
  });
});
