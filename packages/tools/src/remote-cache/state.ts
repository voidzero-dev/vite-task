import { join } from 'node:path';

/** The directory, relative to the current directory, that holds a case's backend. */
export const stateDirectory = 'remote-cache';

/** The path below the backend's origin that every endpoint has. */
export const basePath = '/projects/test';

/** How a running backend is reached, saved in `server.json`. */
export interface ServerInfo {
  /** The endpoint commands use, e.g. `http://127.0.0.1:1234/projects/test`. */
  url: string;
  /** The origin of the control server, e.g. `http://127.0.0.1:1235`. */
  control: string;
  /** Where to request GitHub Actions OIDC tokens, as `ACTIONS_ID_TOKEN_REQUEST_URL`. */
  tokenRequestUrl: string;
}

/** What `start` passes on to the backend's process. */
export interface StartOptions {
  /** The number of entries the namespace keeps per key, if not the Worker's default. */
  entriesPerKey?: number;
  /** Whether the namespace takes uploads from pull requests. */
  pullRequests: boolean;
}

/** `/blob` is for downloads only, not uploads. */
export type FaultRoute = '/fetch' | '/store' | '/blob';

export type FaultKind = '503' | '429' | 'drop' | 'truncate';

export interface FaultRule {
  route: FaultRoute;
  kind: FaultKind;
}

export interface RequiredHeader {
  name: string;
  value: string;
}

/** Per-`run` tap overrides configured before spawning a command and cleared on `/take`. */
export interface RunConfig {
  faults: FaultRule[];
  alwaysFail: FaultRule[];
  requiredHeaders: RequiredHeader[];
  holdStores: number;
  releaseAfterFetches: number;
  summary: boolean;
}

export function serverFile(directory: string): string {
  return join(directory, 'server.json');
}

export function logFile(directory: string): string {
  return join(directory, 'server.log');
}

/** The event of the last `run --github-actions`, as `GITHUB_EVENT_PATH`. */
export function eventFile(directory: string): string {
  return join(directory, 'event.json');
}
