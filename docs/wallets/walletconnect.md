# WalletConnect Integration (superseded)

The Citizen mobile wallet no longer ships WalletConnect. Pairing now uses the Citizen-native relay protocol documented in `wallet/docs/CITIZEN_LINK_PROTOCOL.md`, which needs no third-party project id or cloud account. This document is kept as a reference for the shared `ctzn_*` method contract that both transports use.

!!! tip "Post-quantum logins"
    Login signatures can now be hybrid Ed25519 + ML-DSA-65, so a quantum
    computer cannot forge a session for a stolen identity. See
    [Post-Quantum Login](post-quantum-login.md) for the wire format, the relay
    policy, and how each wallet produces the signature.

## Overview

```
┌─────────┐     WalletConnect v2     ┌──────────────┐
│  dApp   │ ◄──────────────────────► │ Mobile Wallet │
│ (Web)   │   QR code / pairing URI  │  (Flutter)   │
└─────────┘                          └──────────────┘
                                          │
                                    ┌─────┴──────┐
                                    │ User approves│
                                    │ or rejects   │
                                    └─────────────┘
```

## For dApp Developers

### Initialize the Connection

From your web dApp, generate a WalletConnect pairing URI using the WalletConnect v2 SDK:

```typescript
import SignClient from '@walletconnect/sign-client';

const signClient = await SignClient.init({
  projectId: '<your-walletconnect-project-id>',
});

const { uri } = await signClient.connect({
  requiredNamespaces: {
    citizen: {
      chains: ['citizen:mainnet'],
      methods: [
        'ctzn_signAuthChallenge',
        'ctzn_signCitizenTx',
        'ctzn_decryptTransaction',
        'ctzn_getKeyMaterial',
        'ctzn_getEncryptionPublicKey',
      ],
      events: [],
    },
  },
});

// Display `uri` as a QR code for the user to scan
```

### Supported Methods

| Method | Parameters | Returns | Use Case |
|--------|-----------|---------|----------|
| `ctzn_signAuthChallenge` | `[message]` or `[{ message, scheme }]` | `{ signature, algorithm, loginPublicKeyHex? }` | dApp login, classical or hybrid |
| `ctzn_signCitizenTx` | `{ payload: object }` | `{ signature: hex }` | Transaction signing |
| `ctzn_decryptTransaction` | `{ ciphertext: string }` | `{ plaintext: string }` | Data decryption |
| `ctzn_getKeyMaterial` | `{}` | `{ signerDid, publicKey }` | Key retrieval |
| `ctzn_getEncryptionPublicKey` | `{}` | `{ publicKey: hex }` | Encryption key |

### Session Accounts

After pairing, the session exposes two accounts:

- **Signer DID**: `did:key:ed25519:<hex>` - for transaction signing
- **Reader DID**: `did:key:x25519:<hex>` - for data decryption
- **Hybrid login key**: `account.loginPublicKeyHex` on the pairing, present only
  when the wallet can sign post-quantum logins

### Send a Request

```typescript
const result = await signClient.request({
  topic: session.topic,
  chainId: 'citizen:mainnet',
  request: {
    method: 'ctzn_signAuthChallenge',
    params: { challenge: 'login-challenge-12345' },
  },
});

console.log(result.signature); // base64url (classical) or hex hybrid signature

// Post-quantum: ask for the hybrid scheme when the wallet published a key
const hybrid = await signClient.request({
  topic: session.topic,
  chainId: 'citizen:mainnet',
  request: {
    method: 'ctzn_signAuthChallenge',
    params: [{ message: 'login-challenge-12345', scheme: 'citizen_hybrid_ed25519_mldsa65' }],
  },
});

console.log(hybrid.algorithm);        // hybrid-ed25519-mldsa65
console.log(hybrid.loginPublicKeyHex); // 3968 hex characters
```

## For Wallet Users

### Pairing with a dApp

1. Open the **Connect** tab in the mobile wallet
2. The dApp will display a QR code or pairing URI
3. Tap **Scan QR** and point your camera at the code, or tap **Paste URI** to paste manually
4. Review the session proposal - it shows the dApp name and requested methods
5. Tap **Approve** to connect

### Responding to Requests

When a dApp sends a request:

1. A dialog appears showing the request details
2. Review the method and parameters
3. Tap **Approve** or **Reject**
4. The response is sent back to the dApp automatically

### Managing Sessions

The Connect tab shows all active sessions. You can disconnect from a dApp at any time by tapping **Disconnect** on the session card.
