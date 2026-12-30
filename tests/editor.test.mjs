import test from 'node:test';
import assert from 'node:assert/strict';
import {
  extensionOf,
  isRasterImage,
  isSvg,
  isMarkdown,
  isDiagram,
  isImageTab,
  isTextTab,
  languageForRel,
} from '../web/editor.js';

test('tab kind classification covers README formats', () => {
  assert.equal(extensionOf('assets/logo.PNG'), 'png');
  assert.equal(extensionOf('Dockerfile'), '');
  for (const rel of ['a.png', 'a.jpg', 'a.jpeg', 'a.gif', 'a.webp', 'a.bmp', 'a.ico']) {
    assert.equal(isRasterImage(rel), true, rel);
    assert.equal(isImageTab(rel), true, rel);
    assert.equal(isTextTab(rel), false, rel);
  }
  assert.equal(isSvg('icon.svg'), true);
  assert.equal(isMarkdown('README.md'), true);
  assert.equal(isMarkdown('docs/guide.markdown'), true);
  assert.equal(isDiagram('flow.mmd'), true);
  assert.equal(isImageTab('icon.svg'), true);
  assert.equal(isTextTab('icon.svg'), true);
  assert.equal(isRasterImage('main.rs'), false);
});

test('every supported language maps to a CodeMirror extension', () => {
  const rels = [
    'a.js', 'a.jsx', 'a.ts', 'a.tsx', 'a.json', 'a.py', 'a.rs', 'a.c', 'a.cpp',
    'a.java', 'a.go', 'a.html', 'a.css', 'a.svg', 'a.yaml', 'README.md', 'a.sql',
    'Cargo.toml', 'run.sh', 'a.rb', 'a.lua', 'a.hs', 'Dockerfile', 'a.properties',
    'a.ps1', 'a.clj', 'a.proto', 'a.r', 'a.pl', 'a.swift', 'a.diff', 'plain.txt',
  ];
  for (const rel of rels) {
    const ext = languageForRel(rel);
    assert.ok(ext, `extension for ${rel}`);
  }
});
