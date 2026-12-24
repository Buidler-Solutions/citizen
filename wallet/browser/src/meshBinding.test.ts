import { describe, expect, it } from 'vitest';

import { hybridLoginIdentity } from './loginIdentity';
import {
  MESH_APPROVAL_FORMAT,
  MESH_BINDING_DOMAIN,
  MESH_BINDING_FORMAT,
  hybridDid,
  meshBindingSigningMessage,
  signMeshApproval,
  signMeshArtifact,
  signMeshBinding,
  type MeshApproval,
  type MeshBinding
} from './meshBinding';
import { hybridPublicKeys, verifyHybrid } from './pqsign';

const SECRET = new Uint8Array(32).fill(7);
const ADMIN_SECRET = new Uint8Array(32).fill(9);

function request(): MeshBinding {
  return {
    format: MESH_BINDING_FORMAT,
    mesh: 'mesh.home',
    node_id: 'did:key:hybrid-ed25519-mldsa65:node',
    public_key: 'node-key',
    role: 'validator',
    wallet_did: '',
    wallet_public_key: '',
    issued_at_ms: 1_000_000,
    not_after_ms: 2_000_000,
    nonce: 7
  };
}

function approvalFor(binding: MeshBinding): MeshApproval {
  return signMeshApproval(ADMIN_SECRET, {
    format: MESH_APPROVAL_FORMAT,
    mesh: binding.mesh,
    node_id: binding.node_id,
    public_key: binding.public_key,
    role: binding.role,
    binding_nonce: binding.nonce as number,
    admin_wallet_did: '',
    admin_wallet_public_key: '',
    issued_at_ms: Date.now(),
    not_after_ms: Date.now() + 3_600_000,
    nonce: 99
  }).approval;
}

describe('mesh binding', () => {
  it('fills the wallet half from the login identity', () => {
    const identity = hybridLoginIdentity(SECRET);
    const { binding, walletDid } = signMeshBinding(SECRET, request());
    expect(walletDid).toBe(hybridDid(identity.publicKeyHex));
    expect(binding.wallet_did).toBe(walletDid);
    expect(binding.wallet_public_key).toBe(identity.publicKeyHex);
    expect(binding.signature?.startsWith('hybrid-ed25519-mldsa65:')).toBe(true);
  });

  it('signs exactly the canonical binding without its signature', () => {
    const { binding, message } = signMeshBinding(SECRET, request());
    const { signature: _signature, ...unsigned } = binding;
    expect(message).toBe(meshBindingSigningMessage(unsigned as MeshBinding));
    const identity = hybridLoginIdentity(SECRET);
    verifyHybrid({
      publicKeys: hybridPublicKeys(identity.keyring),
      domain: MESH_BINDING_DOMAIN,
      message,
      signature: binding.signature as string
    });
  });

  it('refuses to sign an already signed binding', () => {
    const { binding } = signMeshBinding(SECRET, request());
    expect(() => signMeshBinding(SECRET, binding)).toThrow(/already signed/);
  });
});

describe('mesh artifacts beyond the binding', () => {
  const rotation = {
    format: 'citizen-mesh-rotation-delegation/v1',
    mesh: 'mesh.test',
    node_id: 'did:key:hybrid-ed25519-mldsa65:abc',
    wallet_did: '',
    wallet_public_key: '',
    max_rotations: 3,
    issued_at_ms: 1,
    not_after_ms: 2,
    nonce: 7
  };

  it('dispatches a rotation delegation to the right domain', () => {
    const { artifact, format, signedBy } = signMeshArtifact(SECRET, rotation);
    expect(format).toBe('citizen-mesh-rotation-delegation/v1');
    expect(signedBy.startsWith('did:key:hybrid-ed25519-mldsa65:')).toBe(true);
    expect((artifact as { signature?: string }).signature).toBeTruthy();
    expect((artifact as { wallet_did: string }).wallet_did).toBe(signedBy);
  });

  it('refuses an unknown format instead of signing the wrong domain', () => {
    expect(() => signMeshArtifact(SECRET, { format: 'citizen-mesh-mystery/v1' })).toThrow(
      /unknown mesh artifact format/
    );
  });
});

describe('admin approvals embedded in a binding', () => {
  it('embeds validated approvals under the binding signature', () => {
    const approval = approvalFor(request());
    const { binding, message } = signMeshBinding(SECRET, request(), [approval]);
    expect(binding.approvals).toEqual([approval]);
    expect(message).toContain('"approvals"');
    // The binding signature covers the approvals: without them the canonical
    // bytes differ, so stripping one breaks verification.
    const identity = hybridLoginIdentity(SECRET);
    verifyHybrid({
      publicKeys: hybridPublicKeys(identity.keyring),
      domain: MESH_BINDING_DOMAIN,
      message,
      signature: binding.signature as string
    });
    const stripped: MeshBinding = { ...binding, approvals: [] };
    expect(meshBindingSigningMessage(stripped)).not.toBe(message);
  });

  it('keeps the v1 signature shape when no approvals are given', () => {
    const { binding } = signMeshBinding(SECRET, request());
    expect(binding.approvals).toBeUndefined();
  });

  it('signMeshArtifact forwards approvals for bindings', () => {
    const approval = approvalFor(request());
    const result = signMeshArtifact(
      SECRET,
      request() as unknown as Record<string, unknown>,
      [approval]
    );
    expect((result.artifact as MeshBinding).approvals).toEqual([approval]);
  });

  it('rejects an approval that does not cover the binding (nonce replay)', () => {
    const approval = { ...approvalFor(request()), binding_nonce: 8 };
    expect(() => signMeshBinding(SECRET, request(), [approval])).toThrow(
      /does not cover this binding request \(binding_nonce differs\)/
    );
  });

  it('rejects an unsigned approval request', () => {
    const approval = { ...approvalFor(request()), signature: '' };
    expect(() => signMeshBinding(SECRET, request(), [approval])).toThrow(/not signed/);
  });

  it('rejects an expired approval', () => {
    const approval = { ...approvalFor(request()), not_after_ms: Date.now() - 1 };
    expect(() => signMeshBinding(SECRET, request(), [approval])).toThrow(/expired/);
  });

  it('rejects an approval whose did does not match its key', () => {
    const approval = {
      ...approvalFor(request()),
      admin_wallet_did: 'did:key:hybrid-ed25519-mldsa65:not-the-key'
    };
    expect(() => signMeshBinding(SECRET, request(), [approval])).toThrow(
      /does not match its public key/
    );
  });

  it('rejects a document that is not an approval', () => {
    const notAnApproval = { format: MESH_BINDING_FORMAT } as unknown as MeshApproval;
    expect(() => signMeshBinding(SECRET, request(), [notAnApproval])).toThrow(
      /not a citizen-mesh-approval\/v1 document/
    );
  });

  it('merges approvals already riding on the request', () => {
    const approval = approvalFor(request());
    const withEmbedded: MeshBinding = { ...request(), approvals: [approval] };
    const { binding } = signMeshBinding(SECRET, withEmbedded);
    expect(binding.approvals).toEqual([approval]);
  });
});
