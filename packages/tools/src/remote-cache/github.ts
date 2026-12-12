import { generateKeyPairSync, sign, type KeyObject, type webcrypto } from 'node:crypto';

// A stand-in for GitHub Actions' token service, which issues the OIDC tokens
// that authorize uploads. Its key signs tokens for GitHub's issuer, and the
// backend trusts that key in place of GitHub's.

export const issuer = 'https://token.actions.githubusercontent.com';

/** The repository registered with the backend, whose pushes to `main` may upload. */
export const repository = {
  name: 'owner/repository',
  id: '1',
  ownerId: '1',
  branch: 'refs/heads/main',
};

/** The commit that the merge queue's run builds, and that `main` then moves to. */
const queuedCommit = '2'.repeat(40);

/** A workflow run: what started it, the ref and the commit it builds. */
interface Run {
  event_name: string;
  ref: string;
  /** The commit, which GitHub signs into the run's token as `sha`. */
  sha: string;
  /** A pull request's branches, which GitHub signs into its token. */
  head_ref?: string;
  base_ref?: string;
  /** Variables that the job sets itself, over the ones GitHub gives it. */
  env?: Record<string, string>;
}

/**
 * The workflow run that each request token stands for. A step chooses one with
 * `ACTIONS_ID_TOKEN_REQUEST_TOKEN`; the default is a push to `main`.
 */
const runs: Record<string, Run> = {
  'main-push': { event_name: 'push', ref: repository.branch, sha: '1'.repeat(40) },
  'pull-request': {
    event_name: 'pull_request',
    ref: 'refs/pull/1/merge',
    sha: '3'.repeat(40),
    head_ref: 'feature',
    base_ref: 'main',
  },
  // A pull request stacked on `feature`.
  'stacked-pull-request': {
    event_name: 'pull_request',
    ref: 'refs/pull/2/merge',
    sha: '4'.repeat(40),
    head_ref: 'stacked',
    base_ref: 'feature',
  },
  // A pull request stacked on `stacked`, two deep.
  'deeper-pull-request': {
    event_name: 'pull_request',
    ref: 'refs/pull/5/merge',
    sha: '5'.repeat(40),
    head_ref: 'deeper',
    base_ref: 'stacked',
  },
  // A pull request for `main` that has nothing to do with `feature`.
  'other-pull-request': {
    event_name: 'pull_request',
    ref: 'refs/pull/4/merge',
    sha: '6'.repeat(40),
    head_ref: 'other',
    base_ref: 'main',
  },
  'merge-queue': {
    event_name: 'merge_group',
    ref: 'refs/heads/gh-readonly-queue/main/pr-1-0123456789abcdef',
    sha: queuedCommit,
  },
  // The push that moves `main` to the commit the merge queue built.
  'main-push-after-queue': { event_name: 'push', ref: repository.branch, sha: queuedCommit },
  'scheduled-main': { event_name: 'schedule', ref: repository.branch, sha: '1'.repeat(40) },
  // A pull request whose job sets the variables of a push to `main`, as a
  // workflow can. Its token still says it is a pull request.
  'pull-request-claiming-push': {
    event_name: 'pull_request',
    ref: 'refs/pull/3/merge',
    sha: '7'.repeat(40),
    head_ref: 'claiming',
    base_ref: 'main',
    env: {
      GITHUB_EVENT_NAME: 'push',
      GITHUB_REF: repository.branch,
      GITHUB_HEAD_REF: '',
      GITHUB_BASE_REF: '',
    },
  },
};

export const defaultRequestToken = 'main-push';

/**
 * The variables a GitHub Actions job sets for the run that `requestToken`
 * stands for, which tell `vp` the run's branch and what started it. An
 * unknown request token gets those of the default run.
 */
export function runEnvironment(requestToken: string): Record<string, string> {
  const run = runs[requestToken] ?? runs[defaultRequestToken]!;
  return {
    GITHUB_ACTIONS: 'true',
    GITHUB_EVENT_NAME: run.event_name,
    GITHUB_REF: run.ref,
    GITHUB_SHA: run.sha,
    ...(run.head_ref === undefined ? {} : { GITHUB_HEAD_REF: run.head_ref }),
    ...(run.base_ref === undefined ? {} : { GITHUB_BASE_REF: run.base_ref }),
    ...run.env,
  };
}

/** The key that the backend trusts for upload tokens. */
export interface TrustedKey {
  /** The key ID in each token's header. */
  kid: string;
  publicKey: KeyObject;
  /** The public key as an entry of GitHub's key set. */
  jwk: webcrypto.JsonWebKey & { kid: string };
}

export interface SigningKey extends TrustedKey {
  /**
   * The token that GitHub would issue for `audience` to the run that
   * `requestToken` stands for, or none for an unknown request token.
   */
  issue(requestToken: string, audience: string): string | undefined;
}

function encode(value: unknown): string {
  return Buffer.from(JSON.stringify(value)).toString('base64url');
}

export function createSigningKey(): SigningKey {
  const { publicKey, privateKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
  const kid = 'test';
  return {
    kid,
    publicKey,
    jwk: { ...publicKey.export({ format: 'jwk' }), kid, alg: 'RS256', use: 'sig' },
    issue(requestToken, audience) {
      const run = runs[requestToken];
      if (run === undefined) return undefined;
      const now = Math.floor(Date.now() / 1000);
      const claims = {
        iss: issuer,
        aud: audience,
        sub: `repo:${repository.name}:ref:${run.ref}`,
        iat: now,
        nbf: now,
        exp: now + 300,
        repository: repository.name,
        repository_id: repository.id,
        repository_owner_id: repository.ownerId,
        repository_visibility: 'public',
        ref: run.ref,
        ref_type: 'branch',
        sha: run.sha,
        event_name: run.event_name,
        // GitHub signs a pull request's branches into its token.
        ...(run.head_ref === undefined ? {} : { head_ref: run.head_ref }),
        ...(run.base_ref === undefined ? {} : { base_ref: run.base_ref }),
      };
      const unsigned = `${encode({ alg: 'RS256', typ: 'JWT', kid })}.${encode(claims)}`;
      return `${unsigned}.${sign('sha256', Buffer.from(unsigned), privateKey).toString('base64url')}`;
    },
  };
}
