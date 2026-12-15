import { spawnSync, type SpawnSyncOptions, type SpawnSyncReturns } from 'node:child_process';

/** Prints `message` to standard error and exits with status 1. */
export function fail(message: string): never {
  console.error(`error: ${message}`);
  process.exit(1);
}

function check<T>(command: string, args: readonly string[], result: SpawnSyncReturns<T>): void {
  if (result.error !== undefined) {
    throw result.error;
  }
  if (result.status !== 0) {
    const outcome = result.signal === null ? `exit status ${result.status}` : result.signal;
    fail(`\`${[command, ...args].join(' ')}\` failed: ${outcome}`);
  }
}

/** Runs `command` with inherited standard I/O, exiting if it fails. */
export function run(
  command: string,
  args: readonly string[],
  options: SpawnSyncOptions = {},
): void {
  check(command, args, spawnSync(command, args, { stdio: 'inherit', ...options }));
}

/** Runs `command` and returns its standard output, exiting if it fails. */
export function output(
  command: string,
  args: readonly string[],
  options: Pick<SpawnSyncOptions, 'cwd'> = {},
): string {
  const result = spawnSync(command, args, {
    ...options,
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  check(command, args, result);
  return result.stdout;
}
