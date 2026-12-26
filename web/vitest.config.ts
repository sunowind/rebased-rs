// Vitest configuration for the web views (Wave 1 test foundation).
//
// The suite runs the real Preact JSX pipeline through `@preact/preset-vite`, so component tests
// exercise the same transforms as the shipped bundle. `globals: false` keeps every test file
// explicit (`import { describe, expect, it, vi } from 'vitest'`), which the repo-wide `tsc --noEmit`
// gate prefers because no extra ambient types are pulled into the webview typings.

import preact from '@preact/preset-vite';
import { defineConfig } from 'vitest/config';

export default defineConfig({
  plugins: [preact()],
  test: {
    environment: 'jsdom',
    // Reuse jsdom workers while keeping a separate VM context per test file.
    pool: 'vmThreads',
    globals: false,
    include: ['src/**/__tests__/**/*.test.{ts,tsx}'],
    restoreMocks: true,
  },
});
