/**
 * Admin console (admin wallet only): issue encrypted certificates, list all
 * commitments, decrypt any certificate through the assigned admin reader
 * identity, and grant additional decryptors per certificate (re-sealed
 * amendment entries).
 */

import { SHELL_CSS, WALLET_JS } from "./shell.ts";

export const ADMIN_HTML = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Citizen Certificates — admin console</title>
<style>${SHELL_CSS}</style>
</head>
<body>
<header>
  <div>
    <h1>Citizen Certificates <span style="font-weight:400;font-size:13px;color:#9fb0bd">· admin console</span></h1>
    <p>Issue encrypted certificates (fields + PDF), audit every commitment on chain, and decrypt as the assigned admin reader. Requires the admin wallet.</p>
  </div>
  <div class="whoami" id="whoami">not signed in</div>
</header>
<main>

<section id="login-section">
  <h2>Admin sign-in</h2>
  <p class="sub">Sign the challenge with the admin wallet. Any other wallet is rejected by the server.</p>
  <button type="button" id="login-btn">Connect admin wallet</button>
  <p class="msg" id="wallet-status"></p>
  <p class="msg" id="login-msg"></p>
</section>

<section id="issue-section" class="hidden">
  <h2>Issue a certificate</h2>
  <p class="sub">Fields and PDF are sealed before submission. The admin reader is always authorized; add the recipient's wallet reader DID so the holder can query it themselves.</p>
  <form id="submit-form">
    <div class="row">
      <div>
        <label for="recipient_name">Recipient name</label>
        <input type="text" id="recipient_name" name="recipient_name" required placeholder="e.g. Maria Dela Cruz">
      </div>
      <div>
        <label for="certified_by">Certified by</label>
        <input type="text" id="certified_by" name="certified_by" required placeholder="e.g. Office of the Registrar">
      </div>
    </div>
    <label for="certification_content">Content of the certification</label>
    <textarea id="certification_content" name="certification_content" required placeholder="e.g. Has completed the Civic Records Training Program with distinction..."></textarea>
    <label for="recipient_reader_did">Recipient wallet reader DID (optional — from the user's app)</label>
    <input type="text" id="recipient_reader_did" name="recipient_reader_did" placeholder="did:key:x25519:…">
    <label for="pdf">Certificate PDF (attachment, required)</label>
    <input type="file" id="pdf" name="pdf" accept="application/pdf" required>
    <button type="submit" id="submit-btn">Issue encrypted certificate</button>
    <p class="msg" id="submit-msg"></p>
    <pre id="submit-out" class="hidden"></pre>
  </form>
</section>

<section id="list-section" class="hidden">
  <h2>All certificate commitments</h2>
  <p class="sub">Public metadata only — recipient, issuer, content and PDF remain encrypted. entry_id, data_hash and block location link to the blockchain explorer. Granting a decryptor re-seals the same fields + PDF for the extended reader set as a new amendment entry.</p>
  <button type="button" class="ghost" id="refresh-btn">Refresh</button>
  <div id="list-wrap">
    <table>
      <thead><tr><th>entry_id</th><th>data_hash</th><th>readers</th><th>pdf</th><th>stored in</th><th></th></tr></thead>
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

function renderWhoami() {
  const el = $('whoami');
  if (!session) { el.innerHTML = 'not signed in'; return; }
  el.innerHTML = '<code>' + session.did.slice(0, 34) + '…</code>' +
    (session.admin ? ' <span class="badge admin">ADMIN</span>' : '');
}

function revealAdminSections() {
  $('issue-section').classList.remove('hidden');
  $('list-section').classList.remove('hidden');
}

function redirectToUserApp(reason) {
  const target = '/?admin_rejected=' + encodeURIComponent(reason || 'non-admin wallet');
  window.location.replace(target);
}

function assertAdminSession() {
  // Non-admin signed-in wallets are bounced to the user app immediately.
  if (session && session.admin === false) {
    redirectToUserApp('This wallet is not the admin signer.');
    return false;
  }
  return true;
}

$('login-btn').addEventListener('click', async () => {
  const btn = $('login-btn'); btn.disabled = true;
  setMsg('login-msg', 'Requesting wallet signature…', true);
  try {
    session = await walletLogin();
    if (!session.admin) {
      setMsg('login-msg', 'Wallet is not the admin signer — redirecting to the user certificate app…', false);
      renderWhoami();
      setTimeout(() => redirectToUserApp('This wallet is not the admin signer.'), 1500);
      return;
    }
    setMsg('login-msg', 'Admin session active.', true);
    renderWhoami();
    revealAdminSections();
    await refreshList();
  } catch (error) {
    setMsg('login-msg', 'Login failed: ' + describeWalletError(error), false);
  } finally { btn.disabled = false; }
});

$('submit-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  if (!session || !session.admin) { setMsg('submit-msg', 'Admin session required.', false); return; }
  const btn = $('submit-btn'); btn.disabled = true;
  setMsg('submit-msg', 'Sealing and submitting…', true);
  $('submit-out').classList.add('hidden');
  try {
    const response = await fetch('/api/admin/certificates', { method: 'POST', body: new FormData($('submit-form')) });
    const body = await response.json();
    if (!response.ok) throw new Error(body.error || response.statusText);
    $('submit-out').textContent = JSON.stringify(body, null, 2);
    $('submit-out').classList.remove('hidden');
    setMsg('submit-msg', 'Issued. entry_id: ' + body.entry_id, true);
    await refreshList();
  } catch (error) {
    setMsg('submit-msg', 'Issue failed: ' + error.message, false);
  } finally { btn.disabled = false; }
});

async function refreshList() {
  if (!session || !session.admin) return;
  try {
    const response = await fetch('/api/admin/certificates');
    const body = await response.json();
    if (!response.ok) throw new Error(body.error || response.statusText);
    const rows = (body.certificates || []).map((c) =>
      '<tr><td><a href="' + link('/entry/' + encodeURIComponent(c.entry_id)) + '" target="_blank" rel="noopener"><code>' + c.entry_id.slice(0, 13) + '…</code></a></td>' +
      '<td><a href="' + link('/data-hash?q=' + encodeURIComponent(c.data_hash)) + '" target="_blank" rel="noopener"><code>' + (c.data_hash || '').slice(0, 18) + '…</code></a></td>' +
      '<td><span title="' + (c.authorized_readers || []).join(', ').replace(/"/g, '&quot;') + '">' + (c.authorized_readers || []).length + '</span>' + (c.amends_entry_id ? ' <span class="badge admin" title="amends ' + c.amends_entry_id + '">rev</span>' : '') + '</td>' +
      '<td>' + (c.attachment_present ? 'yes' : 'no') + '</td>' +
      '<td>' + (c.block_height === null || c.block_height === undefined ? '—' : '<a href="' + link('/blocks/' + c.block_height) + '" target="_blank" rel="noopener">block #' + c.block_height + '</a>') + '</td>' +
      '<td><button type="button" class="ghost" data-decrypt="' + c.entry_id + '">decrypt</button> <button type="button" class="ghost" data-grant="' + c.entry_id + '">+ decryptor</button></td></tr>'
    ).join('');
    if (body.explorer_url) explorerUrl = body.explorer_url;
    $('list-body').innerHTML = rows || '<tr><td colspan="6">No certificate commitments yet.</td></tr>';
    setMsg('list-msg', (body.certificates || []).length + ' certificate commitment(s) on chain.', true);
    document.querySelectorAll('[data-decrypt]').forEach((btn) =>
      btn.addEventListener('click', () => decryptEntry(btn.getAttribute('data-decrypt')))
    );
    document.querySelectorAll('[data-grant]').forEach((btn) =>
      btn.addEventListener('click', () => grantReader(btn.getAttribute('data-grant')))
    );
  } catch (error) {
    setMsg('list-msg', 'Listing failed: ' + error.message, false);
  }
}
$('refresh-btn').addEventListener('click', refreshList);

async function grantReader(entryId) {
  const readerDid = window.prompt('Additional decryptor — wallet reader DID (did:key:x25519:…, from the user app share card):');
  if (!readerDid || !readerDid.trim()) return;
  setMsg('list-msg', 'Re-sealing the certificate for the extended reader set…', true);
  try {
    const response = await fetch('/api/admin/certificates/' + encodeURIComponent(entryId) + '/readers', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ reader_did: readerDid.trim() }),
    });
    const body = await response.json();
    if (!response.ok) throw new Error(body.error || response.statusText);
    setMsg('list-msg', 'Decryptor granted — amendment entry ' + body.entry_id + ' (amends ' + body.amends_entry_id + ', ' + (body.authorized_readers || []).length + ' readers now).', true);
    await refreshList();
  } catch (error) {
    setMsg('list-msg', 'Grant failed: ' + error.message, false);
  }
}

async function decryptEntry(entryId) {
  setMsg('list-msg', 'Decrypting as admin reader…', true);
  $('result-card').classList.add('hidden');
  try {
    const response = await fetch('/api/admin/certificates/' + encodeURIComponent(entryId) + '/decrypt', { method: 'POST' });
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

fetch('/api/auth/session').then((r) => r.json()).then((body) => {
  if (!body.authenticated) return;
  session = body;
  if (!assertAdminSession()) return;
  renderWhoami();
  revealAdminSections();
  refreshList();
});
</script>
</body>
</html>
`;
