#!/usr/bin/env node
// Bundles the Tauri webview frontend into dist/. No dev server is required: dist/ is committed
// and embedded into the Rust binary by tauri-build, keeping `cargo build` and the release script
// flow self-contained.
import { build, context } from 'esbuild';
import { copyFileSync, mkdirSync, rmSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const watch = process.argv.includes('--watch');

const options = {
  entryPoints: { app: resolve(root, 'web/main.js'), guard: resolve(root, 'web/guard.js') },
  bundle: true,
  outdir: resolve(root, 'dist'),
  entryNames: '[name]',
  assetNames: 'fonts/[name]-[hash]',
  format: 'esm',
  target: ['safari15', 'chrome100', 'firefox100'],
  minify: !watch,
  sourcemap: false,
  legalComments: 'none',
  loader: {
    '.woff2': 'file',
    '.woff': 'file',
    '.ttf': 'file',
    '.svg': 'file',
    '.png': 'file',
  },
  define: {
    'process.env.NODE_ENV': '"production"',
  },
  logLevel: 'info',
};

function copyHtml() {
  mkdirSync(resolve(root, 'dist'), { recursive: true });
  copyFileSync(resolve(root, 'web/index.html'), resolve(root, 'dist/index.html'));
}

if (watch) {
  copyHtml();
  const ctx = await context(options);
  await ctx.watch();
  console.log('watching web/ ...');
} else {
  rmSync(resolve(root, 'dist'), { recursive: true, force: true });
  mkdirSync(resolve(root, 'dist'), { recursive: true });
  await build(options);
  copyHtml();
  console.log('built dist/');
}
