#!/usr/bin/env node
// Bundles the Tauri webview frontend into dist/. No dev server is required: dist/ is committed
// and embedded into the Rust binary by tauri-build, keeping `cargo build` and the release script
// flow self-contained.
import { build, context } from 'esbuild';
import { copyFileSync, mkdirSync, readFileSync, rmSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const watch = process.argv.includes('--watch');

// Mermaid and KaTeX are three quarters of the code and few files need them, so each is a file of
// its own that loads with the first preview that does.
const lazyLibraries = {
  name: 'lazy-libraries',
  setup(b) {
    b.onResolve({ filter: /^tinta:(mermaid|katex)$/ }, ({ path }) => ({ path: `./${path.slice(6)}.js`, external: true }));
    // Mermaid uses KaTeX too; one copy is enough.
    b.onResolve({ filter: /^katex$/ }, ({ importer }) => (importer.startsWith(resolve(root, 'web')) ? null : { path: './katex.js', external: true }));
    // Every supported webview reads WOFF2.
    b.onLoad({ filter: /katex\.min\.css$/ }, ({ path }) => ({
      contents: readFileSync(path, 'utf8').replace(/,url\([^)]*\.(?:woff|ttf)\) format\("[a-z]+"\)/g, ''),
      loader: 'css',
      resolveDir: dirname(path),
    }));
  },
};

const options = {
  entryPoints: {
    app: resolve(root, 'web/main.js'),
    guard: resolve(root, 'web/guard.js'),
    mermaid: resolve(root, 'web/vendor/mermaid.js'),
    katex: resolve(root, 'web/vendor/katex.js'),
  },
  plugins: [lazyLibraries],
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
