import assert from 'node:assert/strict';
import test from 'node:test';
import { commitBodyHtml } from '../web/commit.js';

test('lines cut by hand become paragraphs again', () => {
  assert.equal(commitBodyHtml('One sentence that\nwas cut.\n\nAnother.\n'), '<p>One sentence that was cut.</p><p>Another.</p>');
  assert.equal(commitBodyHtml(''), '');
  assert.equal(commitBodyHtml('a\r\nb'), '<p>a b</p>');
});

test('lists, code and trailers keep their shape', () => {
  assert.equal(commitBodyHtml('Why:\n- first\n  goes on\n- second'), '<p>Why:</p><ul><li>first goes on</li><li>second</li></ul>');
  assert.equal(commitBodyHtml('3. three\n4. four'), '<ol start="3"><li>three</li><li>four</li></ol>');
  assert.equal(commitBodyHtml('Run:\n\n    npm test\n      -- x'), '<p>Run:</p><pre>npm test\n  -- x</pre>');
  assert.equal(commitBodyHtml('Fix.\n\nSigned-off-by: A <a@b.c>\nReviewed-by: B'), '<p>Fix.</p><p class="trailers">Signed-off-by: A &lt;a@b.c&gt;<br>Reviewed-by: B</p>');
  assert.equal(commitBodyHtml('## Why\nBecause.'), '<p><strong>Why</strong></p><p>Because.</p>');
});

test('nothing in a message becomes part of the page', () => {
  const html = commitBodyHtml('<img src=x onerror=alert(1)> `<b>` https://a.b/c?x="y"><i>.');
  assert.doesNotMatch(html, /<img|<b>|<i>/);
  assert.match(html, /data-path="https:\/\/a\.b\/c\?x=/);
  assert.match(html, /<code>&lt;b&gt;<\/code>/);
});
