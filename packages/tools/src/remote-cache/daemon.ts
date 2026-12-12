import { decode } from 'cbor2/decoder';
import { encode } from 'cbor2/encoder';
import { verify } from 'node:crypto';
import { once } from 'node:events';
import { existsSync, rmSync, writeFileSync } from 'node:fs';
import {
  createServer,
  request as forward,
  type IncomingHttpHeaders,
  type IncomingMessage,
  type Server,
  type ServerResponse,
} from 'node:http';
import type { AddressInfo } from 'node:net';
import { setTimeout as sleep } from 'node:timers/promises';
import { startBackend } from './backend.ts';
import { createSigningKey, defaultRequestToken, repository } from './github.ts';
import {
  basePath,
  serverFile,
  type FaultKind,
  type FaultRoute,
  type RunConfig,
  type ServerInfo,
} from './state.ts';

// The process that `remote-cache-server start` leaves running for one e2e case.
// It serves the backend at the endpoint through a tap that records a line for
// each response. Blob IDs in the lines become numbers in upload order, so
// they're the same on every run. A control server hands the lines to
// `remote-cache-server run` and `stop`, changes blobs and entries for
// `remote-cache-server corrupt-blob` and `expire-entry`, and stands in for
// GitHub Actions' token service.
//
// The backend implements protocol version 1. The tap answers fetches and
// stores as a version 2 server does, with the backend's storage: it keeps the
// entries of each partition under a key of their own, takes a store's
// partition from its token, applies version 2's write policy, and gives a
// store that names a blob in place of an upload a copy of that blob. Started
// with `--old-server`, the tap forwards requests and responses unchanged.

const directory = process.argv[2]!;
/** The number of entries the namespace keeps per key, if not the Worker's default. */
const entriesPerKey =
  process.argv[3] === undefined || process.argv[3] === 'default'
    ? undefined
    : Number(process.argv[3]);
/** Whether the namespace also takes uploads from pull requests that target the main branch. */
const pullRequests = process.argv[4] === 'pull-requests';
/** Whether the tap answers as a version 2 server. See the top of this file. */
const currentServer = process.argv[5] !== 'old-server';
/**
 * The protocol version each answer carries. The Worker this tool pins predates
 * the header, as every version 1 server does.
 */
const protocolHeader: Record<string, string> = currentServer
  ? { 'vp-remote-cache-protocol': '2' }
  : {};
/** Stop after this long without requests, e.g. when a case timed out before its stop step. */
const idleTimeout = 10 * 60 * 1000;
/** Headers about a single connection. Node sets them for each hop itself. */
const hopByHop = new Set([
  'connection',
  'keep-alive',
  'proxy-connection',
  'transfer-encoding',
  'upgrade',
]);

const signingKey = createSigningKey();
/** Request lines that no `run` or `stop` has taken yet. */
const requests: string[] = [];
/** Problems on the backend's side, which make `stop` fail. */
const anomalies: string[] = [];
/** The ID of each stored blob, in upload order. Blob number `n` is at `n - 1`. */
const blobs: string[] = [];
/**
 * The blob that each copy stands for. A version 2 server lets entries share a
 * blob. The backend keeps a blob per entry, so an entry stored with the ID of
 * another's blob gets a copy, which request lines show by the original's
 * number.
 */
const blobCopies = new Map<string, string>();
/** The partitions that hold an entry, by name. */
const partitions = new Set<string>();
/** The blobs whose entries expire when the blob is next requested. */
const expireBeforeDownload = new Set<string>();
/** Per-run FIFO fault queues configured by `POST /configure`. */
const faults = new Map<FaultRoute, FaultKind[]>();
/** Per-run permanent faults configured by `POST /configure`. */
const alwaysFail = new Map<FaultRoute, FaultKind>();
/** Per-run required headers on cache routes (and forbidden on `/token`). */
const requiredHeaders = new Map<string, string>();

interface StoreGate {
  holdTarget: number;
  releaseAfterFetches: number;
  inFlight: number;
  maxInFlight: number;
  fetches: number;
  released: boolean;
  waiters: Array<() => void>;
}

let storeGate: StoreGate | undefined;
/**
 * The file whose appearance releases the answers that this run holds: those to
 * fetches that find only entries without a blob, as a run manifest's does.
 */
let manifestHold: { path: string; released: boolean } | undefined;
let summaryMode = false;
let lastUse = Date.now();
let stopping = false;

function matchFaultRoute(route: string): FaultRoute | undefined {
  if (route === '/fetch' || route === '/store') return route;
  if (route.startsWith('/blob/')) return '/blob';
  return undefined;
}

function nextFault(route: string): FaultKind | undefined {
  const faultRoute = matchFaultRoute(route);
  if (faultRoute === undefined) return undefined;
  return alwaysFail.get(faultRoute) ?? faults.get(faultRoute)?.shift();
}

function releaseStoreGateIfReady(): void {
  if (
    storeGate !== undefined &&
    !storeGate.released &&
    storeGate.inFlight >= storeGate.holdTarget &&
    storeGate.fetches >= storeGate.releaseAfterFetches
  ) {
    storeGate.released = true;
    for (const wake of storeGate.waiters.splice(0)) wake();
  }
}

function resetRunConfig(): void {
  faults.clear();
  alwaysFail.clear();
  requiredHeaders.clear();
  if (storeGate !== undefined) {
    storeGate.released = true;
    for (const wake of storeGate.waiters.splice(0)) wake();
    storeGate = undefined;
  }
  if (manifestHold !== undefined) {
    manifestHold.released = true;
    manifestHold = undefined;
  }
  summaryMode = false;
}

/** Wait until the file of `hold` exists, or the run that holds answers is over. */
async function untilReleased(hold: { path: string; released: boolean }): Promise<void> {
  while (!hold.released && !existsSync(hold.path)) await sleep(10);
}

function hasAllRequiredHeaders(headers: IncomingHttpHeaders): boolean {
  for (const [name, expected] of requiredHeaders) {
    if (headers[name] !== expected) return false;
  }
  return true;
}

function summarizeRequests(taken: string[], maxConcurrentStores: number | undefined): string[] {
  const counts = new Map<string, number>();
  for (const line of taken) counts.set(line, (counts.get(line) ?? 0) + 1);
  const lines = [...counts.entries()]
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([line, count]) => `${line} x${count}`);
  if (maxConcurrentStores !== undefined) {
    lines.push(`max_concurrent_stores=${maxConcurrentStores}`);
  }
  return lines;
}

/**
 * `taken` with each run of consecutive fetch lines sorted. A lookup sends its
 * fetches in parallel, so the order they finish in varies between runs.
 */
function orderFetches(taken: string[]): string[] {
  const lines: string[] = [];
  let fetches: string[] = [];
  for (const line of [...taken, '']) {
    if (line.startsWith('POST /fetch ')) {
      fetches.push(line);
      continue;
    }
    lines.push(...fetches.sort());
    fetches = [];
    if (line !== '') lines.push(line);
  }
  return lines;
}

function endToEnd(headers: IncomingHttpHeaders): IncomingHttpHeaders {
  return Object.fromEntries(Object.entries(headers).filter(([name]) => !hopByHop.has(name)));
}

/** The fields of a CBOR map. */
function cborFields(body: Buffer): Record<string, unknown> {
  try {
    const value: unknown = decode(body);
    if (typeof value === 'object' && value !== null) return value as Record<string, unknown>;
  } catch {
    // Not CBOR. vp reports the malformed response itself.
  }
  return {};
}

/** The number of the blob with ID `id`: its place in upload order, or that of the blob it copies. */
function blobNumber(id: string): number | undefined {
  const index = blobs.indexOf(blobCopies.get(id) ?? id);
  return index === -1 ? undefined : index + 1;
}

/**
 * `partition` as a request line shows it: nothing for `protected`, and a
 * queue's commit cut to seven characters, e.g. `queue:2222222`.
 */
function partitionLabel(partition: string): string {
  if (partition === 'protected') return '';
  const commit = /^queue:(.+)$/.exec(partition)?.[1];
  return commit === undefined ? partition : `queue:${commit.slice(0, 7)}`;
}

/**
 * The blob numbers of an exact fetch's entries, in the order of the
 * partitions the fetch names and newest first within one, e.g. `[3, 1]`. An
 * entry without a blob shows `-`, and one outside `protected` shows its
 * partition, e.g. `[3, shared:feature 2]`.
 */
function entryBlobs(entries: unknown): string | undefined {
  if (!Array.isArray(entries)) return undefined;
  const numbers = entries.map((entry: unknown) => {
    const fields =
      typeof entry === 'object' && entry !== null ? (entry as Record<string, unknown>) : {};
    const id = fields['blob_id'];
    const number = id === null ? '-' : String((typeof id === 'string' && blobNumber(id)) || '?');
    const partition = fields['class'];
    const label = typeof partition === 'string' ? partitionLabel(partition) : '';
    return label === '' ? number : `${label} ${number}`;
  });
  return `[${numbers.join(', ')}]`;
}

/** `route` with a stored blob's ID replaced by its number. */
function numbered(route: string): string {
  const id = /^\/blob\/(.+)$/.exec(route)?.[1];
  const number = id === undefined ? undefined : blobNumber(id);
  return number === undefined ? route : `/blob/${number}`;
}

/** The name that a fetch gives to every `shared` partition. */
const anyShared = 'shared:*';

/** Whether `name` names a partition: `protected`, `shared:<branch>` or `queue:<commit>`. */
function isPartition(name: unknown): name is string {
  return (
    typeof name === 'string' && name !== anyShared && /^(protected|(shared|queue):.+)$/.test(name)
  );
}

/**
 * `data` as a plain `Uint8Array`, which cbor2 encodes as a byte string. It
 * decodes byte strings as Buffers, and encodes a Buffer as a map.
 */
function bytes(data: Uint8Array): Uint8Array {
  return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
}

/**
 * The key under which the backend keeps the entries of `key` in `partition`.
 * The backend keeps the newest entries of each key, so each partition keeps
 * its own.
 */
function partitionKey(key: Uint8Array, partition: string): Uint8Array {
  return bytes(
    partition === 'protected' ? key : Buffer.concat([key, Buffer.from(`\0${partition}`)]),
  );
}

/** The claims of a token that the stand-in token service signed. */
interface Claims {
  aud?: string;
  event_name?: string;
  ref?: string;
  /** A pull request's head branch. */
  head_ref?: string;
  /** The commit the run builds. */
  sha?: string;
}

/** The claims of the request's token, if it carries one this tool issued. */
function verifiedClaims(headers: IncomingHttpHeaders): Claims | undefined {
  const token = /^Bearer (.+)$/.exec(headers.authorization ?? '')?.[1];
  const [header, payload, signature] = token?.split('.') ?? [];
  if (header === undefined || payload === undefined || signature === undefined) return undefined;
  const signed = Buffer.from(`${header}.${payload}`);
  if (!verify('sha256', signed, signingKey.publicKey, Buffer.from(signature, 'base64url'))) {
    return undefined;
  }
  return JSON.parse(Buffer.from(payload, 'base64url').toString()) as Claims;
}

/**
 * The partition of the entries that the run of `claims` stores, by version
 * 2's write policy, or none if the policy rejects the run. A push to the
 * registered branch stores in `protected`. A run of that branch's merge queue
 * stores in `queue:<commit>`, the commit its token states. A pull request of
 * any base stores in `shared:<branch>`, the head branch its token states,
 * where the namespace takes pull requests.
 */
function writerPartition(claims: Claims): string | undefined {
  const branch = repository.branch.slice('refs/heads/'.length);
  const ref = claims.ref ?? '';
  if (claims.event_name === 'push' && ref === repository.branch) return 'protected';
  if (
    claims.event_name === 'merge_group' &&
    ref.startsWith(`refs/heads/gh-readonly-queue/${branch}/`) &&
    claims.sha
  ) {
    return `queue:${claims.sha}`;
  }
  if (
    claims.event_name === 'pull_request' &&
    pullRequests &&
    /^refs\/pull\/[1-9]\d*\/merge$/.test(ref) &&
    claims.head_ref
  ) {
    return `shared:${claims.head_ref}`;
  }
  return undefined;
}

/** An answer of the tap. */
interface Answer {
  status: number;
  body: Uint8Array;
  /** The request's line, without its label. */
  line: string;
  /** Whether a fetch found entries, none of them with a blob. */
  blobless?: boolean;
}

function textAnswer(status: number, text: string): Answer {
  return { status, body: Buffer.from(text), line: String(status) };
}

/** An entry of a fetch response. */
interface WireEntry {
  value: Uint8Array;
  blob_id: string | null;
  /** The name of the entry's partition. */
  class?: string;
}

/**
 * The partitions that hold an entry among those `named` names, each once, in
 * the order it names them. `shared:*` names every `shared` partition, by
 * name. A name of no partition is skipped.
 */
function namedPartitions(named: unknown[]): string[] {
  const found = new Set<string>();
  for (const name of named) {
    if (name === anyShared) {
      const shared = [...partitions].filter((partition) => partition.startsWith('shared:'));
      for (const partition of shared.sort()) found.add(partition);
    } else if (isPartition(name) && partitions.has(name)) {
      found.add(name);
    }
  }
  return [...found];
}

/**
 * Answer a fetch from the partitions its `accept` field names, and from
 * `protected` alone without one.
 */
async function partitionedFetch(url: string, payload: Buffer): Promise<Answer> {
  const fields = cborFields(payload);
  const key = fields['key'];
  if (!(key instanceof Uint8Array)) return textAnswer(400, 'Invalid request');
  const named = Array.isArray(fields['accept']) ? (fields['accept'] as unknown[]) : ['protected'];
  const replies = await Promise.all(
    namedPartitions(named).map(async (trust) => {
      const reply = await fetch(`${backend.origin}${url}`, {
        method: 'POST',
        headers: { 'content-type': 'application/cbor' },
        body: encode({ key: partitionKey(key, trust), secondary_key: new Uint8Array() }),
      });
      return { trust, status: reply.status, body: Buffer.from(await reply.arrayBuffer()) };
    }),
  );
  const entries: WireEntry[] = [];
  for (const { trust, status, body } of replies) {
    if (status === 404) continue;
    if (status !== 200) return { status, body, line: String(status) };
    const found = cborFields(body);
    // A version 1 backend answers a key without entries with the key that
    // last shares its empty secondary key.
    if (found['kind'] !== 'exact' || !Array.isArray(found['entries'])) continue;
    for (const entry of found['entries'] as WireEntry[]) {
      entries.push({ value: bytes(entry.value), blob_id: entry.blob_id, class: trust });
    }
  }
  if (entries.length === 0) return { ...textAnswer(404, 'Not found'), line: 'miss' };
  return {
    status: 200,
    body: encode({ kind: 'exact', entries }),
    line: `200 exact ${entryBlobs(entries)}`,
    blobless: entries.every((entry) => entry.blob_id === null),
  };
}

/**
 * `payload`, a multipart body with `boundary`, with the body of its
 * `metadata` part passed through `change`. None if the part is missing or
 * `change` rejects it.
 */
function changeMetadata(
  payload: Buffer,
  boundary: string,
  change: (metadata: Buffer) => Uint8Array | undefined,
): Buffer | undefined {
  const header = payload.indexOf('name="metadata"');
  const start = header === -1 ? -1 : payload.indexOf('\r\n\r\n', header);
  const end = start === -1 ? -1 : payload.indexOf(`\r\n--${boundary}`, start + 4);
  if (end === -1) return undefined;
  const changed = change(payload.subarray(start + 4, end));
  return changed && Buffer.concat([payload.subarray(0, start + 4), changed, payload.subarray(end)]);
}

/** `payload`, a multipart body that ends with `boundary`'s closing line, with a `blob` part of `blob` added. */
function withBlobPart(payload: Buffer, boundary: string, blob: Uint8Array): Buffer | undefined {
  const end = payload.lastIndexOf(`\r\n--${boundary}--`);
  if (end === -1) return undefined;
  const part = `\r\n--${boundary}\r\nContent-Disposition: form-data; name="blob"\r\nContent-Type: application/octet-stream\r\n\r\n`;
  return Buffer.concat([payload.subarray(0, end), Buffer.from(part), blob, payload.subarray(end)]);
}

/**
 * Store an entry in the partition that the request's token earns. The backend
 * takes it with a token of a push to the registered branch, the one run its
 * write policy accepts.
 *
 * A store that names a `blob_id` and uploads no blob shares the blob of that
 * ID, which a fetch returned. The backend keeps a blob per entry, so the new
 * entry gets a copy.
 */
async function partitionedStore(
  url: string,
  headers: IncomingHttpHeaders,
  payload: Buffer,
): Promise<Answer> {
  const claims = verifiedClaims(headers);
  if (claims?.aud === undefined) return textAnswer(401, 'Invalid credentials');
  const partition = writerPartition(claims);
  if (partition === undefined) return textAnswer(403, 'Write not permitted');
  const contentType = headers['content-type'] ?? '';
  const matched = /boundary=(?:"([^"]+)"|([^;\s]+))/.exec(contentType);
  const boundary = matched?.[1] ?? matched?.[2] ?? '';
  let sharedBlob: string | undefined;
  let body = changeMetadata(payload, boundary, (metadata) => {
    const fields = cborFields(metadata);
    const key = fields['key'];
    const value = fields['value'];
    if (!(key instanceof Uint8Array) || !(value instanceof Uint8Array)) return undefined;
    if (typeof fields['blob_id'] === 'string') sharedBlob = fields['blob_id'];
    return encode({
      key: partitionKey(key, partition),
      secondary_key: new Uint8Array(),
      value: bytes(value),
    });
  });
  if (body === undefined) return textAnswer(400, 'Invalid request');
  if (sharedBlob !== undefined) {
    if (payload.includes('name="blob"')) return textAnswer(400, 'Invalid request');
    const blob = await fetch(`${backend.origin}${url.replace(/\/store$/, '')}/blob/${sharedBlob}`);
    if (blob.status !== 200) {
      await blob.arrayBuffer();
      return textAnswer(404, 'Not found');
    }
    body = withBlobPart(body, boundary, new Uint8Array(await blob.arrayBuffer()));
    if (body === undefined) return textAnswer(400, 'Invalid request');
  }
  const token = signingKey.issue(defaultRequestToken, claims.aud);
  const reply = await fetch(`${backend.origin}${url}`, {
    method: 'POST',
    headers: { authorization: `Bearer ${token}`, 'content-type': contentType },
    body,
  });
  const answer = Buffer.from(await reply.arrayBuffer());
  if (reply.status !== 200)
    return { status: reply.status, body: answer, line: String(reply.status) };
  partitions.add(partition);
  const blobId = cborFields(answer)['blob_id'];
  if (typeof blobId === 'string') {
    if (sharedBlob === undefined) blobs.push(blobId);
    else blobCopies.set(blobId, blobCopies.get(sharedBlob) ?? sharedBlob);
  }
  const shared = sharedBlob === undefined ? undefined : `blob ${blobNumber(sharedBlob) ?? '?'}`;
  return {
    status: 200,
    body: answer,
    line: ['200', partitionLabel(partition), shared].filter(Boolean).join(' '),
  };
}

const tap = createServer((request, response) => {
  lastUse = Date.now();
  const path = new URL(request.url ?? '/', 'http://localhost').pathname;
  const route = path.startsWith(basePath) ? path.slice(basePath.length) : path;
  const label = `${request.method} ${numbered(route)}`;
  if (requiredHeaders.size > 0 && !hasAllRequiredHeaders(request.headers)) {
    // Drain the full request body before replying so the client never sees a
    // write-side reset before reading the 403 response.
    request.resume();
    request.on('end', () => {
      const body = 'Missing required header';
      requests.push(`${label} 403`);
      response.writeHead(403, {
        'content-type': 'text/plain',
        'content-length': String(body.length),
        connection: 'close',
      });
      response.end(body);
    });
    return;
  }
  const fault = nextFault(route);
  if (fault !== undefined && fault !== 'truncate') {
    // Drain the full request body before replying or closing so the client
    // never sees a write-side reset before reading the injected status.
    request.resume();
    request.on('end', () => {
      if (fault === '503') {
        requests.push(`${label} 503`);
        response.writeHead(503, {
          'retry-after': '60',
          connection: 'close',
          'content-length': '4',
        });
        response.end('busy');
      } else if (fault === '429') {
        requests.push(`${label} 429`);
        response.writeHead(429, {
          'retry-after': '5',
          connection: 'close',
          'content-length': '12',
        });
        response.end('rate limited');
      } else {
        requests.push(`${label} drop`);
        response.destroy();
      }
    });
    return;
  }
  if (route === '/fetch' && storeGate !== undefined) {
    storeGate.fetches += 1;
    releaseStoreGateIfReady();
  }
  const id = /^\/blob\/(.+)$/.exec(route)?.[1];
  if (id !== undefined && expireBeforeDownload.delete(id)) {
    // The client sent this request after the fetch's response, so the entry
    // expires between the two.
    backend.expireEntry(id).then(
      () => pass(request, response, route, label, fault === 'truncate'),
      (error: unknown) => {
        anomalies.push(`${label} failed to expire its entry: ${String(error)}`);
        response.writeHead(502).end();
      },
    );
  } else {
    pass(request, response, route, label, fault === 'truncate');
  }
});

/** Forward a request to the backend and its response back, recording the response's line. */
function pass(
  request: IncomingMessage,
  response: ServerResponse,
  route: string,
  label: string,
  truncateBlob: boolean,
): void {
  let clientGone = false;
  let backendReply: IncomingMessage | undefined;
  let upstream: ReturnType<typeof forward> | undefined;
  const activeGate = route === '/store' ? storeGate : undefined;
  let countedInFlight = false;
  const releaseInFlight = () => {
    if (countedInFlight && activeGate !== undefined) {
      countedInFlight = false;
      activeGate.inFlight -= 1;
    }
  };

  // The client can disconnect before the response ends, e.g. after Ctrl-C.
  response.on('close', () => {
    if (response.writableFinished) return;
    clientGone = true;
    releaseInFlight();
    upstream?.destroy();
  });

  // Buffer the body once it has all arrived, so it goes out with the headers
  // before the Worker can answer. Sending part of it after a rejection fails
  // if the connection was reset, and that can lose the answer before it's
  // read.
  const body: Buffer[] = [];
  request.on('data', (chunk: Buffer) => body.push(chunk));
  request.on('end', () => {
    void forwardBuffered(Buffer.concat(body));
  });

  async function forwardBuffered(payload: Buffer): Promise<void> {
    if (clientGone) return;
    if (activeGate !== undefined) {
      activeGate.inFlight += 1;
      activeGate.maxInFlight = Math.max(activeGate.maxInFlight, activeGate.inFlight);
      countedInFlight = true;
      releaseStoreGateIfReady();
      if (!activeGate.released) {
        await new Promise<void>((resolve) => {
          activeGate.waiters.push(resolve);
        });
      }
      if (clientGone) {
        releaseInFlight();
        return;
      }
    }
    if (currentServer && (route === '/fetch' || route === '/store')) {
      const answered =
        route === '/fetch'
          ? partitionedFetch(request.url!, payload)
          : partitionedStore(request.url!, request.headers, payload);
      let answer: Answer;
      try {
        answer = await answered;
      } catch (error) {
        releaseInFlight();
        anomalies.push(`${label} failed: ${String(error)}`);
        if (!clientGone) response.writeHead(502).end();
        return;
      }
      if (answer.status >= 500) anomalies.push(`${label} got ${answer.status} from the backend`);
      if (answer.blobless === true && manifestHold !== undefined) await untilReleased(manifestHold);
      // As below, before the headers go out.
      releaseInFlight();
      if (clientGone) return;
      requests.push(`${label} ${answer.line}`);
      response.writeHead(answer.status, {
        'content-length': String(answer.body.length),
        ...protocolHeader,
      });
      response.end(answer.body);
      return;
    }
    upstream = forward(
      `${backend.origin}${request.url}`,
      { method: request.method!, headers: endToEnd(request.headers) },
      (reply) => {
        backendReply = reply;
        const status = reply.statusCode!;
        if (status >= 500) anomalies.push(`${label} got ${status} from the backend`);
        if (truncateBlob && status === 200) {
          const blobChunks: Buffer[] = [];
          reply.on('data', (chunk: Buffer) => blobChunks.push(chunk));
          reply.on('end', () => {
            const full = Buffer.concat(blobChunks);
            const cut = Math.min(Math.floor(full.length / 2), Math.max(0, full.length - 1));
            requests.push(`${label} truncate`);
            response.writeHead(200, {
              'content-length': String(full.length),
              connection: 'close',
            });
            response.write(full.subarray(0, cut), () => {
              response.destroy();
            });
          });
          return;
        }
        // Decrement in-flight count strictly before writing headers so the
        // client cannot release its upload slot and overlap the next store.
        releaseInFlight();
        response.writeHead(status, { ...endToEnd(reply.headers), ...protocolHeader });
        // Fetch and store responses are CBOR maps with the kind and entries, or
        // the blob ID.
        const chunks: Buffer[] = [];
        if ((route === '/fetch' || route === '/store') && status === 200) {
          reply.on('data', (chunk: Buffer) => chunks.push(chunk));
        }
        reply.pipe(response);
        response.on('finish', () => {
          const fields = chunks.length > 0 ? cborFields(Buffer.concat(chunks)) : {};
          const blobId = fields['blob_id'];
          if (route === '/store' && typeof blobId === 'string') blobs.push(blobId);
          const kind = route === '/fetch' ? fields['kind'] : undefined;
          const entries = route === '/fetch' ? entryBlobs(fields['entries']) : undefined;
          // A key without entries gets a 404 while the namespace holds no
          // record that shares its empty secondary key, and the name of such a
          // record afterwards. vp reads both as a miss. Which of them a fetch
          // gets depends on the stores that finished before it, so both show
          // as `miss`.
          const missed = route === '/fetch' && (status === 404 || kind === 'fallback');
          requests.push(
            missed
              ? `${label} miss`
              : [label, status, kind, entries].filter((part) => part !== undefined).join(' '),
          );
        });
      },
    );
    upstream.on('error', (error) => {
      releaseInFlight();
      // The Worker rejects an upload by its headers, answering before it reads
      // the body, and then closes the connection, which can reset it after the
      // answer.
      if (clientGone || backendReply?.complete) return;
      anomalies.push(`${label} failed: ${error.message}`);
      if (response.headersSent) response.destroy();
      else response.writeHead(502).end();
    });
    upstream.end(payload);
  }
}

const control = createServer((request, response) => {
  lastUse = Date.now();
  const reply = (value: unknown) => {
    response.writeHead(200, { 'content-type': 'application/json' });
    response.end(JSON.stringify(value));
  };
  const url = new URL(request.url ?? '/', 'http://localhost');
  if (request.method === 'POST' && request.url === '/configure') {
    const chunks: Buffer[] = [];
    request.on('data', (chunk: Buffer) => chunks.push(chunk));
    request.on('end', () => {
      const config = JSON.parse(Buffer.concat(chunks).toString()) as RunConfig;
      resetRunConfig();
      for (const rule of config.faults) {
        const queue = faults.get(rule.route) ?? [];
        queue.push(rule.kind);
        faults.set(rule.route, queue);
      }
      for (const rule of config.alwaysFail) {
        alwaysFail.set(rule.route, rule.kind);
      }
      for (const header of config.requiredHeaders) {
        requiredHeaders.set(header.name, header.value);
      }
      if (config.holdManifestsUntil !== null) {
        manifestHold = { path: config.holdManifestsUntil, released: false };
      }
      if (config.holdStores > 0) {
        storeGate = {
          holdTarget: config.holdStores,
          releaseAfterFetches: config.releaseAfterFetches,
          inFlight: 0,
          maxInFlight: 0,
          fetches: 0,
          released: false,
          waiters: [],
        };
      }
      summaryMode = config.summary;
      reply(null);
    });
    return;
  }
  request.resume();
  if (request.method === 'GET' && url.pathname === '/token') {
    for (const [name, expected] of requiredHeaders) {
      const actual = request.headers[name];
      // OIDC token requests always carry `authorization: Bearer <request-token>`,
      // so only flag `authorization` if the cache's own required value leaked.
      if (name === 'authorization' ? actual === expected : actual !== undefined) {
        anomalies.push(`GET /token unexpectedly received cache header '${name}'`);
      }
    }
    // The request token stands for the workflow run, as in GitHub Actions.
    const requestToken = /^Bearer (.+)$/.exec(request.headers.authorization ?? '')?.[1];
    const audience = url.searchParams.get('audience');
    const value =
      requestToken === undefined || audience === null
        ? undefined
        : signingKey.issue(requestToken, audience);
    if (value === undefined) response.writeHead(401).end();
    else reply({ count: 1, value });
    return;
  }
  const [, change, number] =
    /^\/(corrupt-blob|expire-entry|expire-before-download)\/(\d+)$/.exec(request.url ?? '') ?? [];
  if (request.method === 'POST' && request.url === '/take') {
    const taken = orderFetches(requests.splice(0));
    const lines = summaryMode ? summarizeRequests(taken, storeGate?.maxInFlight) : taken;
    resetRunConfig();
    reply(lines);
  } else if (request.method === 'POST' && number !== undefined) {
    const id = blobs[Number(number) - 1];
    if (id === undefined) {
      response.writeHead(404).end();
      return;
    }
    if (change === 'expire-before-download') {
      expireBeforeDownload.add(id);
      reply(null);
      return;
    }
    const changed =
      change === 'corrupt-blob'
        ? backend.writeBlob(id, Buffer.from('corrupt'))
        : backend.expireEntry(id);
    changed.then(
      () => reply(null),
      (error: unknown) => {
        console.error(error);
        response.writeHead(500).end();
      },
    );
  } else if (request.method === 'POST' && request.url === '/stop') {
    response.on('finish', () => void stop());
    reply({ requests: orderFetches(requests.splice(0)), anomalies });
  } else {
    response.writeHead(404).end();
  }
});

async function listen(server: Server): Promise<number> {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return (server.address() as AddressInfo).port;
}

async function stop(): Promise<void> {
  if (stopping) return;
  stopping = true;
  rmSync(serverFile(directory), { force: true });
  for (const server of [tap, control]) {
    server.close();
    server.closeAllConnections();
  }
  await backend.close();
  process.exit(0);
}

// Keep pooled connections alive past the client's 30 s pool idle timeout so a
// slow gap between requests never races Node's 5 s default keep-alive cutoff.
tap.keepAliveTimeout = 60_000;
const controlOrigin = `http://127.0.0.1:${await listen(control)}`;
const info: ServerInfo = {
  url: `http://127.0.0.1:${await listen(tap)}${basePath}`,
  control: controlOrigin,
  tokenRequestUrl: `${controlOrigin}/token?api-version=2.0`,
};
// Upload tokens carry the endpoint as their audience, so the backend learns it
// before the first request.
const backend = await startBackend({
  basePath,
  directory,
  endpoint: info.url,
  entriesPerKey,
  pullRequests,
  key: signingKey,
  registered: repository,
});
writeFileSync(serverFile(directory), `${JSON.stringify(info, null, 2)}\n`);
process.on('SIGTERM', () => void stop());
setInterval(() => {
  // The e2e harness removes case directories when the test run ends.
  if (!existsSync(directory) || Date.now() - lastUse > idleTimeout) void stop();
}, 1000);
process.send?.('ready');
process.disconnect?.();
