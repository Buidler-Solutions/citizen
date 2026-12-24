/**
 * Public user webapp: an informative demo landing for visitors without a
 * wallet session, and — after the Citizen browser-wallet handshake — the
 * holder's certificate console (query + decrypt the certificates addressed
 * to the wallet's x25519 reader key).
 */

import { SHELL_CSS, WALLET_JS } from "./shell.ts";

export const USER_HTML = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Citizen Certificates — NFT-style certificate demo</title>
<style>${SHELL_CSS}
  .hero { text-align: left; }
  .hero .badge { background: #10241c; color: #9fe3c3; margin-bottom: 12px; }
  .hero h2 { font-size: 22px; margin: 6px 0 10px; }
  .hero p.lead { font-size: 14px; color: #33424f; margin: 0 0 16px; line-height: 1.55; }
  .features { display: grid; grid-template-columns: repeat(auto-fit, minmax(230px, 1fr)); gap: 12px; margin-top: 18px; }
  .feature { border: 1px solid #e0e4e9; border-radius: 8px; padding: 14px 16px; background: #fbfcfd; }
  .feature h3 { margin: 0 0 6px; font-size: 13.5px; }
  .feature p { margin: 0; font-size: 12.5px; color: #5c6b78; line-height: 1.5; }
  .feature .num { display: inline-block; font-size: 11px; font-weight: 700; color: #0f62d6; letter-spacing: .5px; margin-bottom: 6px; }
</style>
</head>
<body>
<header>
  <div>
    <h1>Citizen Certificates <span style="font-weight:400;font-size:13px;color:#9fb0bd">· demo app</span></h1>
    <p>Encrypted, NFT-style certificates anchored on the Citizen protocol — chain-only storage, no database.</p>
  </div>
  <div class="whoami" id="whoami">not signed in</div>
</header>
<main>

<section id="hero" class="hero">
  <span class="badge">CITIZEN PROTOCOL DEMO</span>
  <h2>This demo Cert-App showcases how the Citizen protocol handles NFT-style certificates</h2>
  <p class="lead">
    A registrar issues a certificate (recipient name, certified by, certification content, and the PDF file)
    as a tamper-evident commitment on the Citizen ledger. The certificate details and PDF are sealed
    end-to-end — only the certificate holder's wallet and the issuing registrar can decrypt them — while
    anyone can verify the commitment, its data hash, and the block that stores it on the public explorer.
  </p>
  <div class="features">
    <div class="feature">
      <span class="num">01 · ISSUE</span>
      <h3>NFT-style on-chain commitment</h3>
      <p>Each certificate is committed to the <code>forms.commitment</code> namespace with a unique
      object id and sha256 data hash — a non-fungible, tamper-evident record like an NFT mint.</p>
    </div>
    <div class="feature">
      <span class="num">02 · SEAL</span>
      <h3>End-to-end encryption</h3>
      <p>Fields are sealed with hybrid X25519 + chacha20-poly1305; the PDF is AES-256-GCM sealed in the
      node's off-chain encrypted file store. Data keys are wrapped per authorized reader.</p>
    </div>
    <div class="feature">
      <span class="num">03 · OWN</span>
      <h3>Wallet-gated holder access</h3>
      <p>Connect your wallet to prove ownership of your reader key — the app lists and decrypts only the
      certificates addressed to you. No accounts, no passwords, no database.</p>
    </div>
    <div class="feature">
      <span class="num">04 · VERIFY</span>
      <h3>Public verifiability</h3>
      <p>Entry id, data hash, and block placement of every commitment link to the blockchain explorer for
      independent verification by anyone.</p>
    </div>
  </div>
  <p class="msg hidden" id="admin-rejected"></p>
  <button type="button" id="login-btn">Connect Citizen Wallet</button>
  <p class="msg" id="wallet-status"></p>
  <p class="msg" id="login-msg"></p>
  <p class="sub" style="margin-top:14px">The handshake signs a one-time challenge with your wallet's ed25519 key
  (browser extension) — the app never sees your private keys. Your wallet's x25519 reader key is used to find
  certificates addressed to you.</p>
</section>

<section id="my-section" class="hidden">
  <div class="card" id="share-card">
    <h3>Your reader identity</h3>
    <p class="sub">Share this reader key with the certificate issuer (registrar) so they can issue certificates readable by your wallet:</p>
    <p class="kv"><b>Reader DID</b> <code id="share-reader-did"></code></p>
    <p class="kv"><b>x25519 public key</b> <code id="share-reader-pub"></code></p>
  </div>
  <h2 style="margin-top:16px">My certificates</h2>
  <p class="sub">Public commitments on chain that name your wallet as an authorized reader. entry_id, data_hash and block location link to the blockchain explorer. Decrypt to reveal recipient, issuer, content, and the PDF.</p>
  <button type="button" class="ghost" id="refresh-btn">Refresh</button>
  <div id="list-wrap">
    <table>
      <thead><tr><th>entry_id</th><th>data_hash</th><th>issued (unix)</th><th>stored in</th><th></th></tr></thead>
      <tbody id="list-body"></tbody>
    </table>
  </div>
  <p class="msg" id="list-msg"></p>
  <div class="card hidden" id="result-card">
    <h3 id="result-title">Certificate</h3>
    <div id="result-fields"></div>
    <div class="dl" id="pdf-link"></div>
  </div>
</section>

</main>
<script>
${WALLET_JS}

let session = null;
let explorerUrl = 'http://127.0.0.1:8885';
const link = (path) => explorerUrl.replace(ALL_TRAILING_SLASHES, '') + path;

(function showAdminRejection() {
  const rejected = new URLSearchParams(window.location.search).get('admin_rejected');
  if (!rejected) return;
  const el = $('admin-rejected');
  el.textContent = 'Admin console access denied: ' + rejected + ' — this is the user certificate app.';
  el.className = 'msg err';
  el.classList.remove('hidden');
  window.history.replaceState({}, '', '/');
})();

function renderAuthState() {
  const hero = $('hero');
  const my = $('my-section');
  const el = $('whoami');
  if (session) {
    hero.classList.add('hidden');
    my.classList.remove('hidden');
    el.innerHTML =
      '<code>' + session.did.slice(0, 34) + '…</code>' +
      (session.admin ? ' <span class="badge admin">ADMIN</span>' : '') +
      (session.reader_did ? '<br>reader <code>' + session.reader_did.slice(0, 30) + '…</code>' : '');
    if (session.reader_did) {
      $('share-reader-did').textContent = session.reader_did;
      $('share-reader-pub').textContent = session.reader_public_key_hex || '';
    }
  } else {
    hero.classList.remove('hidden');
    my.classList.add('hidden');
    el.innerHTML = 'not signed in';
  }
}

async function refreshSession() {
  try {
    const response = await fetch('/api/auth/session');
    const body = await response.json();
    session = body.authenticated ? body : null;
  } catch { session = null; }
  renderAuthState();
  return session;
}

$('login-btn').addEventListener('click', async () => {
  const btn = $('login-btn'); btn.disabled = true;
  setMsg('login-msg', 'Requesting wallet handshake — check the wallet side panel…', true);
  try {
    session = await walletLogin();
    setMsg('login-msg', 'Signed in as ' + session.did, true);
    renderAuthState();
    await refreshList();
  } catch (error) {
    setMsg('login-msg', 'Login failed: ' + describeWalletError(error), false);
  } finally { btn.disabled = false; }
});

async function refreshList() {
  if (!session) { setMsg('list-msg', 'Sign in to list your certificates.', false); return; }
  if (!session.reader_did) { setMsg('list-msg', 'Your wallet did not share an x25519 reader key — certificates cannot be matched to you.', false); return; }
  try {
    const response = await fetch('/api/my/certificates');
    const body = await response.json();
    if (!response.ok) throw new Error(body.error || response.statusText);
    const rows = (body.certificates || []).map((c) =>
      '<tr><td><a href="' + link('/entry/' + encodeURIComponent(c.entry_id)) + '" target="_blank" rel="noopener"><code>' + c.entry_id.slice(0, 13) + '…</code></a></td>' +
      '<td><a href="' + link('/data-hash?q=' + encodeURIComponent(c.data_hash)) + '" target="_blank" rel="noopener"><code>' + (c.data_hash || '').slice(0, 18) + '…</code></a></td>' +
      '<td>' + c.timestamp + '</td>' +
      '<td>' + (c.block_height === null || c.block_height === undefined ? '—' : '<a href="' + link('/blocks/' + c.block_height) + '" target="_blank" rel="noopener">block #' + c.block_height + '</a>') + '</td>' +
      '<td><button type="button" class="ghost" data-decrypt="' + c.entry_id + '">decrypt</button></td></tr>'
    ).join('');
    if (body.explorer_url) explorerUrl = body.explorer_url;
    $('list-body').innerHTML = rows || '<tr><td colspan="5">No certificates addressed to your wallet yet.</td></tr>';
    setMsg('list-msg', (body.certificates || []).length + ' certificate(s) for your wallet.', true);
    document.querySelectorAll('[data-decrypt]').forEach((btn) =>
      btn.addEventListener('click', () => decryptEntry(btn.getAttribute('data-decrypt')))
    );
  } catch (error) {
    setMsg('list-msg', 'Listing failed: ' + error.message, false);
  }
}
$('refresh-btn').addEventListener('click', refreshList);

async function decryptEntry(entryId) {
  setMsg('list-msg', 'Decrypting…', true);
  $('result-card').classList.add('hidden');
  try {
    const response = await fetch('/api/my/certificates/' + encodeURIComponent(entryId) + '/decrypt', { method: 'POST' });
    const body = await response.json();
    if (!response.ok) throw new Error(body.error || response.statusText);
    const f = body.fields || {};
    const rows = [
      ['Recipient', f.recipient_name],
      ['Certified by', f.certified_by],
      ['Content', f.certification_content],
      ['Submitted at', f.submitted_at],
    ].map(([k, v]) => '<p class="kv"><b>' + k + '</b> ' + (v ?? '') + '</p>').join('');
    $('result-title').innerHTML = 'Certificate <a href="' + link('/entry/' + encodeURIComponent(entryId)) + '" target="_blank" rel="noopener"><code>' + entryId.slice(0, 13) + '…</code></a>';
    $('result-fields').innerHTML = rows;
    if (body.pdf) {
      const binary = atob(body.pdf.pdf_base64);
      const bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
      const blobUrl = URL.createObjectURL(new Blob([bytes], { type: body.pdf.mime_type }));
      $('pdf-link').innerHTML = 'PDF verified (' + body.pdf.sha256 + '): <a href="' + blobUrl + '" download="' + body.pdf.filename + '">download ' + body.pdf.filename + '</a>';
    } else {
      $('pdf-link').innerHTML = '';
    }
    $('result-card').classList.remove('hidden');
    setMsg('list-msg', 'Decrypted.', true);
  } catch (error) {
    setMsg('list-msg', 'Decrypt failed: ' + error.message, false);
  }
}

refreshSession().then((s) => { if (s) refreshList(); });
</script>
</body>
</html>
`;
