import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { createBrowserApi } from "../lib/browserEngine";
import { resetStudio, useStudio } from "../store/studio";

interface ObsStatus {
  running: boolean;
  port: number | null;
  address: string | null;
  authRequired: boolean;
  connections: number;
  identified: number;
  revision: number;
  lastError: string | null;
}

const stopped: ObsStatus = {
  running: false,
  port: null,
  address: null,
  authRequired: false,
  connections: 0,
  identified: 0,
  revision: 0,
  lastError: null,
};
const runningOn = (port: number, authRequired: boolean): ObsStatus => ({
  ...stopped,
  running: true,
  port,
  address: `127.0.0.1:${port}`,
  authRequired,
});

// Tauri 相当のバックエンドに、OBS WebSocket の 3 メソッドだけを差し込んだ API。
const obsApi = () => {
  let current: ObsStatus = stopped;
  const start = vi.fn(async (port: number, password: string | null) => {
    current = runningOn(port, password !== null);
    return current;
  });
  const stop = vi.fn(async () => {
    current = stopped;
    return current;
  });
  const status = vi.fn(async () => current);
  const api = {
    ...createBrowserApi(),
    backend: "tauri" as const,
    startObsWebsocket: start,
    stopObsWebsocket: stop,
    getObsWebsocketStatus: status,
  };
  return { api, start, stop, status };
};

const setup = async (api: Parameters<typeof resetStudio>[0]) => {
  await resetStudio(api);
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("button", { name: "ゲーム配信" });
  return user;
};

const openIntegration = async (user: ReturnType<typeof userEvent.setup>) => {
  await user.click(screen.getByRole("button", { name: "設定" }));
  const dialog = within(screen.getByRole("dialog", { name: "設定" }));
  await user.click(dialog.getByRole("button", { name: "外部連携" }));
  return dialog;
};

type Dialog = Awaited<ReturnType<typeof openIntegration>>;
const toggleOf = (dialog: Dialog) =>
  dialog.queryByRole("switch", { name: /有効/ }) ?? dialog.getByRole("checkbox", { name: /有効/ });
const portOf = (dialog: Dialog) => dialog.getByLabelText(/ポート/, { selector: "input" }) as HTMLInputElement;
const passwordOf = (dialog: Dialog) =>
  dialog.getByLabelText(/パスワード/, { selector: "input" }) as HTMLInputElement;

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
});

describe("設定 > 外部連携 (OBS WebSocket)", () => {
  it("shows_integration_tab_with_port_password_toggle_status", async () => {
    const { api } = obsApi();
    const user = await setup(api);
    const dialog = await openIntegration(user);

    expect(toggleOf(dialog)).not.toBeChecked();
    expect(portOf(dialog).value).toBe("4455");
    const password = passwordOf(dialog);
    expect(password).toHaveAttribute("type", "password");
    expect(password).toHaveAttribute("maxlength", "256");
    expect(dialog.getByRole("status")).toHaveTextContent("停止中");
  });

  it("toggle_on_calls_start_with_port_and_null_password_when_empty", async () => {
    const { api, start } = obsApi();
    const user = await setup(api);
    const dialog = await openIntegration(user);

    expect(dialog.getByText(/認証なし/)).toBeVisible();
    await user.click(toggleOf(dialog));

    await waitFor(() => expect(start).toHaveBeenCalledTimes(1));
    expect(start).toHaveBeenCalledWith(4455, null);
    await waitFor(() =>
      expect(dialog.getByRole("status")).toHaveTextContent(/稼働中.*127\.0\.0\.1:4455.*接続 0/),
    );
    expect(toggleOf(dialog)).toBeChecked();
  });

  it("toggle_off_calls_stop_and_shows_stopped", async () => {
    const { api, start, stop } = obsApi();
    const user = await setup(api);
    const dialog = await openIntegration(user);

    await user.click(toggleOf(dialog));
    await waitFor(() => expect(start).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(dialog.getByRole("status")).toHaveTextContent("稼働中"));

    await user.click(toggleOf(dialog));
    await waitFor(() => expect(stop).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(dialog.getByRole("status")).toHaveTextContent("停止中"));
    expect(toggleOf(dialog)).not.toBeChecked();
  });

  it("start_failure_shows_alert_and_keeps_toggle_off", async () => {
    const { api, start } = obsApi();
    start.mockRejectedValueOnce("bind failed: Address already in use");
    const user = await setup(api);
    const dialog = await openIntegration(user);

    await user.click(toggleOf(dialog));
    const alert = await dialog.findByRole("alert");
    expect(alert).toHaveTextContent(/Address already in use/);
    expect(toggleOf(dialog)).not.toBeChecked();
    expect(dialog.getByRole("status")).not.toHaveTextContent("稼働中");
  });

  it("controls_stay_enabled_while_on_air", async () => {
    const { api, start } = obsApi();
    const user = await setup(api);
    await user.click(screen.getByRole("button", { name: "録画を開始" }));
    await screen.findByRole("button", { name: "録画を停止" });

    const dialog = await openIntegration(user);
    // 他の設定項目はオンエア中に無効化されるが、外部連携は対象外
    expect(toggleOf(dialog)).toBeEnabled();
    expect(portOf(dialog)).toBeEnabled();
    expect(passwordOf(dialog)).toBeEnabled();

    await user.click(toggleOf(dialog));
    await waitFor(() => expect(start).toHaveBeenCalledTimes(1));
    // 稼働中はポートとパスワードだけを固定し、トグルは操作できる
    await waitFor(() => expect(portOf(dialog)).toBeDisabled());
    expect(passwordOf(dialog)).toBeDisabled();
    expect(toggleOf(dialog)).toBeEnabled();
  });

  it("browser_backend_shows_desktop_only_notice", async () => {
    const user = await setup(createBrowserApi());
    const dialog = await openIntegration(user);

    expect(dialog.getByText(/デスクトップ版でのみ利用できます/)).toBeVisible();
    expect(toggleOf(dialog)).toBeDisabled();
  });

  it("password_is_never_written_to_local_storage", async () => {
    const secret = "hunter2-secret-xyz";
    const { api, start } = obsApi();
    const user = await setup(api);
    const dialog = await openIntegration(user);

    await user.type(passwordOf(dialog), secret);
    await user.click(toggleOf(dialog));
    await waitFor(() => expect(start).toHaveBeenCalledWith(4455, secret));
    await waitFor(() => expect(dialog.getByRole("status")).toHaveTextContent("稼働中"));

    for (const storage of [localStorage, sessionStorage]) {
      for (let i = 0; i < storage.length; i += 1) {
        const key = storage.key(i)!;
        expect(key).not.toContain(secret);
        expect(storage.getItem(key) ?? "").not.toContain(secret);
      }
    }
    expect(JSON.stringify(useStudio.getState().project)).not.toContain(secret);
  });
});
