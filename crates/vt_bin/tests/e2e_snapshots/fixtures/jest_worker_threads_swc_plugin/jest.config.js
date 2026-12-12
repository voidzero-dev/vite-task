const nextJest = require('next/jest');

// `next/jest` transforms each test file with Next.js's SWC, including the
// plugins in `next.config.mjs`, on the thread that runs the file.
module.exports = nextJest({ dir: __dirname })({
  // Run test files on worker threads, which Jest ends when the run finishes.
  workerThreads: true,
  // With a memory limit set, Jest always runs test files on workers, rather
  // than deciding from how long earlier runs took.
  workerIdleMemoryLimit: '1GB',
});
