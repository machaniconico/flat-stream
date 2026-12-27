export interface UpdateManifestPlatform {
  url: string;
  sha256: string;
}

export interface UpdateManifest {
  version: string;
  notes?: string;
  pub_date?: string;
  platforms: Record<string, UpdateManifestPlatform>;
}

export interface BuildUpdateManifestInput {
  version: string;
  repo: string;
  tag: string;
  files: Array<
    | string
    | {
        name?: string;
        path?: string;
        content?: string | Uint8Array;
        data?: string | Uint8Array;
        buffer?: string | Uint8Array;
      }
  >;
  notes?: string;
  pubDate?: string;
}

export interface BuildUpdateManifestResult {
  manifest: UpdateManifest;
  sums: string;
  readonly sha256Sums: string;
  readonly sha256sums: string;
  readonly sumsText: string;
}

export function resolvePlatformTarget(filename: string): string | null;

export function buildUpdateManifest(
  input: BuildUpdateManifestInput,
): BuildUpdateManifestResult;
