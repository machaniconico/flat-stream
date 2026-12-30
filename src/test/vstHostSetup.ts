import { vi } from "vitest";

// Testing Library looks for the Jest clock API to drain zero-delay timers
// after user events while the host polling clock is faked.
vi.stubGlobal("jest", { advanceTimersByTime: vi.advanceTimersByTime });
