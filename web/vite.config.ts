import { resolve } from 'node:path';
import { defineConfig } from 'vite';
import preact from '@preact/preset-vite';

export default defineConfig({
  plugins: [preact()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
  },
  build: {
    target: 'esnext',
    // Tauri embeds these assets locally, without HTTP compression.
    reportCompressedSize: false,
    rollupOptions: {
      input: {
        main: resolve(__dirname, 'index.html'),
        merge: resolve(__dirname, 'merge.html'),
        diff: resolve(__dirname, 'diff.html'),
      },
    },
  },
});
