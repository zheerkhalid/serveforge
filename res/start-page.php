<?php
// The ServeForge start page on http://localhost/ (generated; "Reset to default" restores it).
if (isset($_GET['phpinfo'])) { phpinfo(); exit; }
$info = @json_decode(@file_get_contents(__DIR__ . '/stack.json'), true) ?: array();
$sites = $info['sites'] ?? array();
$tools = $info['tools'] ?? array();
function h($s) { return htmlspecialchars((string)$s, ENT_QUOTES, 'UTF-8'); }
?><!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>ServeForge &middot; localhost</title>
<style>
  :root { --bg:#0f1418; --card:#161d23; --border:#26313a; --text:#e8eef2; --muted:#9aa8b3; --accent:#2dd4bf; }
  @media (prefers-color-scheme: light) { :root { --bg:#f3f6f8; --card:#fff; --border:#d9e1e7; --text:#141f29; --muted:#566572; --accent:#0f766e; } }
  * { box-sizing: border-box; }
  body { margin:0; font:15px/1.5 "Segoe UI", system-ui, sans-serif; background:var(--bg); color:var(--text); }
  main { max-width: 980px; margin: 40px auto; padding: 0 20px; }
  h1 { font-size: 28px; margin: 0 0 4px; } h2 { font-size: 18px; margin: 28px 0 10px; }
  p.sub { color: var(--muted); margin: 0 0 18px; }
  .grid { display:grid; grid-template-columns: repeat(auto-fill, minmax(280px, 1fr)); gap: 12px; }
  a.card { display:block; background:var(--card); border:1px solid var(--border); border-radius:12px; padding:14px 16px; color:inherit; text-decoration:none; }
  a.card:hover { border-color: var(--accent); }
  .name { font-weight: 600; } .meta { color: var(--muted); font-size: 13px; }
  .tag { display:inline-block; border:1px solid var(--border); border-radius:6px; padding:0 6px; font-size:12px; color:var(--muted); margin-right:4px; }
  footer { color: var(--muted); font-size: 13px; margin: 32px 0; }
</style>
</head>
<body>
<main>
  <h1>It works.</h1>
  <p class="sub">ServeForge is serving this page with PHP <?= h(PHP_VERSION) ?>. Put a folder in <code><?= h($info['www'] ?? 'www') ?></code> and it becomes a site.</p>

  <h2>Sites</h2>
  <?php if (!$sites): ?>
    <p class="sub">No sites yet. Create one on the Sites page of ServeForge.</p>
  <?php else: ?>
  <div class="grid">
    <?php foreach ($sites as $s): ?>
      <a class="card" href="<?= h($s['url']) ?>">
        <div class="name"><?= h($s['domain']) ?></div>
        <div class="meta"><span class="tag"><?= h($s['server']) ?></span><?php if (!empty($s['php'])): ?><span class="tag">PHP <?= h($s['php']) ?></span><?php endif; ?><?php if (!empty($s['https'])): ?><span class="tag">HTTPS</span><?php endif; ?></div>
      </a>
    <?php endforeach; ?>
  </div>
  <?php endif; ?>

  <h2>Tools</h2>
  <div class="grid">
    <?php foreach ($tools as $t): ?>
      <a class="card" href="<?= h($t['url']) ?>"><div class="name"><?= h($t['name']) ?></div><div class="meta"><?= h($t['text']) ?></div></a>
    <?php endforeach; ?>
    <a class="card" href="?phpinfo=1"><div class="name">PHP information</div><div class="meta">phpinfo() of PHP <?= h(PHP_VERSION) ?></div></a>
  </div>
  <footer>ServeForge &middot; a local development stack. This page is only for this PC.</footer>
</main>
</body>
</html>
