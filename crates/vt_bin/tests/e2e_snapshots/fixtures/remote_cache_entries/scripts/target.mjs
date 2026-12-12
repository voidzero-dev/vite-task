import { getEnv } from '@voidzero-dev/vite-task-client';

console.log(`TARGET=${getEnv('TARGET', { tracked: true }) ?? '(unset)'}`);
