/** Shared CSS + wallet-login JS used by both certificate app pages. */

export const SHELL_CSS = `
  :root { color-scheme: light; }
  * { box-sizing: border-box; }
  body { font-family: ui-sans-serif, system-ui, -apple-system, sans-serif; margin: 0; background: #f4f5f7; color: #17202a; }
  header { background: #101820; color: #e8eef2; padding: 18px 28px; display: flex; justify-content: space-between; align-items: center; gap: 12px; flex-wrap: wrap; }
  header h1 { margin: 0; font-size: 18px; letter-spacing: .3px; }
  header p { margin: 4px 0 0; font-size: 12.5px; color: #9fb0bd; }
  .whoami { font-size: 12px; color: #9fb0bd; text-align: right; }
  .whoami code { color: #d5e2ea; background: none; }
  main { max-width: 980px; margin: 0 auto; padding: 24px 18px 60px; display: grid; gap: 22px; }
  section { background: #fff; border: 1px solid #e0e4e9; border-radius: 10px; padding: 20px 22px; }
  h2 { margin: 0 0 4px; font-size: 15px; }
  .sub { margin: 0 0 14px; font-size: 12.5px; color: #5c6b78; }
  label { display: block; font-size: 12.5px; font-weight: 600; margin: 12px 0 4px; }
  input[type=text], input[type=file], textarea { width: 100%; padding: 9px 10px; border: 1px solid #c9d1d9; border-radius: 7px; font-size: 13.5px; background: #fbfcfd; }
  textarea { min-height: 92px; resize: vertical; font-family: inherit; }
  button { margin-top: 14px; background: #0f62d6; border: 0; color: #fff; padding: 10px 18px; border-radius: 7px; font-size: 13.5px; font-weight: 600; cursor: pointer; }
  button:hover { background: #0b4fae; }
  button:disabled { opacity: .55; cursor: wait; }
  button.ghost { background: #eef2f6; color: #17202a; }
  pre { background: #0d1117; color: #c9d1d9; padding: 12px 14px; border-radius: 8px; font-size: 11.5px; overflow: auto; max-height: 320px; margin: 12px 0 0; white-space: pre-wrap; word-break: break-all; }
  table { width: 100%; border-collapse: collapse; font-size: 12.5px; }
  th, td { text-align: left; padding: 7px 8px; border-bottom: 1px solid #edf0f3; vertical-align: top; }
  th { color: #5c6b78; font-weight: 600; font-size: 11.5px; text-transform: uppercase; letter-spacing: .4px; }
  code { background: #eef2f6; padding: 1px 5px; border-radius: 4px; font-size: 11.5px; word-break: break-all; }
  .row { display: flex; gap: 10px; } .row > * { flex: 1; }
  .msg { font-size: 12.5px; margin: 10px 0 0; }
  .msg.ok { color: #0a7a3d; } .msg.err { color: #c0392b; }
  .dl { margin-top: 10px; font-size: 12.5px; } .dl a { color: #0f62d6; }
  .hidden { display: none; }
  .badge { display: inline-block; font-size: 10.5px; font-weight: 700; letter-spacing: .5px; border-radius: 5px; padding: 2px 7px; }
  .badge.admin { background: #1c3a5e; color: #cfe3f5; }
  .card { border: 1px solid #e0e4e9; border-radius: 8px; padding: 14px 16px; margin-top: 12px; background: #fbfcfd; }
  .card h3 { margin: 0 0 8px; font-size: 13.5px; }
  .kv { font-size: 12.5px; margin: 3px 0; } .kv b { display: inline-block; min-width: 130px; color: #5c6b78; }
`;

export const WALLET_JS = `
const $ = (id) => document.getElementById(id);
const ALL_TRAILING_SLASHES = /[\\/]+$/;
const setMsg = (id, text, ok) => { const el = $(id); el.textContent = text; el.className = 'msg ' + (ok ? 'ok' : 'err'); };
const walletProvider = () => window.citizen || window.ctzn || null;

function describeWalletError(error) {
  const message = error && error.message ? String(error.message) : String(error);
  if (message.includes('not detected') || message.includes('isCitizenWallet')) {
    return 'Citizen browser wallet not detected. Load the extension (chrome://extensions → Load unpacked → wallet/browser/dist), enable it, then RELOAD this page.';
  }
  if (message.includes('ERR_WALLET_NOT_CONFIGURED')) {
    return 'The wallet has no active wallet yet. Open the Citizen wallet side panel (toolbar icon), create or unlock a wallet, then press Connect again.';
  }
  if (message.includes('ERR_ORIGIN_BLOCKED')) {
    return 'This site is blocked in wallet permissions. Open the wallet side panel → permissions → allow this origin.';
  }
  if (message.includes('timed out')) {
    return 'The wallet did not respond in time. Click the Citizen wallet toolbar icon once to wake the side panel, then press Connect again.';
  }
  if (message.includes('ERR_WALLET_LOCKED') || message.includes('locked')) {
    return 'The wallet is locked. Unlock it in the side panel, then press Connect again.';
  }
  return message;
}

function renderWalletStatus() {
  const el = $('wallet-status');
  if (!el) return;
  const provider = walletProvider();
  if (provider && provider.isCitizenWallet) {
    el.textContent = 'Wallet extension: detected';
    el.className = 'msg ok';
  } else {
    el.textContent = 'Wallet extension: NOT detected — install/enable the Citizen wallet (unpacked from wallet/browser/dist) and reload this page';
    el.className = 'msg err';
  }
}

window.addEventListener('citizen#initialized', renderWalletStatus);
window.addEventListener('ctzn#initialized', renderWalletStatus);
document.addEventListener('DOMContentLoaded', renderWalletStatus);

function bytesToBase64Url(bytes) {
  let binary = '';
  for (const b of new Uint8Array(bytes)) binary += String.fromCharCode(b);
  return btoa(binary).replace(/\\+/g, '-').replace(/\\//g, '_').replace(/=+$/, '');
}

async function walletLogin() {
  const provider = walletProvider();
  if (!provider || typeof provider.request !== 'function') {
    throw new Error('Citizen browser wallet not detected on window.citizen/window.ctzn. Install or enable the extension and reload the page.');
  }
  const signer = await provider.request({ method: 'ctzn_getCitizenSigner' });
  let readerDid = null;
  try {
    const reader = await provider.request({ method: 'ctzn_getEncryptionPublicKey' });
    readerDid = reader && reader.readerDid ? reader.readerDid : null;
  } catch (e) { /* wallet may not share the reader key */ }
  const challengeResponse = await fetch('/api/auth/challenge', {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ did: signer.did }),
  });
  const challengeBody = await challengeResponse.json();
  if (!challengeResponse.ok) throw new Error(challengeBody.error || 'challenge failed');
  const signed = await provider.request({ method: 'ctzn_signAuthChallenge', params: [challengeBody.challenge] });
  const verifyResponse = await fetch('/api/auth/verify', {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      did: signer.did,
      signature: signed.signature,
      challenge: challengeBody.challenge,
      reader_did: readerDid,
    }),
  });
  const verifyBody = await verifyResponse.json();
  if (!verifyResponse.ok) throw new Error(verifyBody.error || 'login failed');
  return verifyBody;
}
`;
