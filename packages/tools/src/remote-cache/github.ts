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

/**
 * The workflow run that each request token stands for. A step chooses one with
 * `ACTIONS_ID_TOKEN_REQUEST_TOKEN`; the default is a push to `main`.
 */
const runs: Record<string, { event_name: string; ref: string; env?: Record<string, string> }> = {
  'main-push': { event_name: 'push', ref: repository.branch },
  'pull-request': {
    event_name: 'pull_request',
    ref: 'refs/pull/1/merge',
    env: { GITHUB_HEAD_REF: 'feature', GITHUB_BASE_REF: 'main' },
  },
  // A pull request stacked on `feature`.
  'stacked-pull-request': {
    event_name: 'pull_request',
    ref: 'refs/pull/2/merge',
    env: { GITHUB_HEAD_REF: 'stacked', GITHUB_BASE_REF: 'feature' },
  },
  'merge-queue': {
    event_name: 'merge_group',
    ref: 'refs/heads/gh-readonly-queue/main/pr-1-0123456789abcdef',
  },
  'scheduled-main': { event_name: 'schedule', ref: repository.branch },
  // A pull request whose job sets the variables of a push to `main`, as a
  // workflow can. Its token still says it is a pull request.
  'pull-request-claiming-push': {
    event_name: 'pull_request',
    ref: 'refs/pull/3/merge',
    env: { GITHUB_EVENT_NAME: 'push', GITHUB_REF: repository.branch },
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
        event_name: run.event_name,
        // GitHub signs a pull request's branches into its token.
        ...(run.env?.['GITHUB_HEAD_REF'] === undefined
          ? {}
          : { head_ref: run.env['GITHUB_HEAD_REF'] }),
        ...(run.env?.['GITHUB_BASE_REF'] === undefined
          ? {}
          : { base_ref: run.env['GITHUB_BASE_REF'] }),
      };
      const unsigned = `${encode({ alg: 'RS256', typ: 'JWT', kid })}.${encode(claims)}`;
      return `${unsigned}.${sign('sha256', Buffer.from(unsigned), privateKey).toString('base64url')}`;
    },
  };
}
