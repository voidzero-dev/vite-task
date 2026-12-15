/**
 * Prints the notes of a `prebuilt-*` tag's GitHub Release.
 *
 * Usage: node release-notes.ts <owner>/<repository> <commit> <tag>
 *
 * `<commit>` is the full hash of the commit the tag's prebuilt files are
 * built from.
 */
import { fail } from './exec.ts';

const [repository, commit, tag, ...rest] = process.argv.slice(2);
if (repository === undefined || commit === undefined || tag === undefined || rest.length > 0) {
  fail('usage: node release-notes.ts <owner>/<repository> <commit> <tag>');
}

const url = `https://github.com/${repository}`;
const short = commit.slice(0, 8);
process.stdout.write(`> [!NOTE]
> This is not a release of vite-task. To use vite-task, install [Vite+](https://viteplus.dev) and run tasks with \`vp run\`.

Building \`fspy\` from source needs nightly Cargo (\`-Z bindeps\`). This tag lets you depend on it at commit [\`${short}\`](${url}/commit/${commit}) with stable Rust.

### Usage

\`\`\`toml
[dependencies]
fspy = { git = "${url}", tag = "${tag}" }
\`\`\`

\`fspy\`'s build script downloads the asset it needs from the list below. The assets cover x86_64 and aarch64 on Linux, macOS, and Windows. The \`vt-client-napi-*\` assets are for \`vt\`, which \`vp run\` uses.

To check that an asset came from this repository's \`Prebuilt tag\` workflow:

\`\`\`bash
gh attestation verify <asset> --repo ${repository} \\
  --signer-workflow ${repository}/.github/workflows/prebuilt.yml --source-ref refs/heads/main
\`\`\`
`);
