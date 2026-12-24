/**
 * Mesh admission bindings, signed by the wallet login identity.
 *
 * The binding is the mesh's only credential: a node presents it and the
 * coordinator verifies the wallet signature. Deriving the signing key from the
 * login identity (see `loginIdentity.ts`) means the `did:key` that admits a
 * node is the same `did:key` the extension and the mobile app show for the
 * account, so any of them can authorize a node.
 */
import { canonicalJson } from './canonical';
import { hybridLoginIdentity, signHybridLogin } from './loginIdentity';

export const MESH_BINDING_FORMAT = 'citizen-mesh-binding/v1';
export const MESH_BINDING_DOMAIN = 'citizen.mesh.binding.v1';
export const MESH_APPROVAL_FORMAT = 'citizen-mesh-approval/v1';
export const MESH_APPROVAL_DOMAIN = 'citizen.mesh.approval.v1';
export const MESH_ROTATION_FORMAT = 'citizen-mesh-rotation-delegation/v1';
export const MESH_ROTATION_DOMAIN = 'citizen.mesh.rotation.v1';
export const HYBRID_DID_PREFIX = 'did:key:hybrid-ed25519-mldsa65:';

export interface MeshBinding {
  format: string;
  mesh: string;
  node_id: string;
  public_key: string;
  role: string;
  wallet_did: string;
  wallet_public_key: string;
  issued_at_ms: number;
  not_after_ms: number;
  nonce?: number;
  approvals?: MeshApproval[];
  signature?: string;
}

export function hybridDid(publicKeyHex: string): string {
  return `${HYBRID_DID_PREFIX}${publicKeyHex}`;
}

/**
 * Canonical bytes the wallet signs: sorted keys, no whitespace, `signature`
 * removed. Identical to the coordinator's `signing_bytes`.
 */
export function meshBindingSigningMessage(binding: MeshBinding): string {
  const { signature: _signature, ...unsigned } = binding;
  return canonicalJson(unsigned);
}

/**
 * Validates the admin approvals that will be embedded in a binding, the same
 * way the coordinator validates them, so a bad approval fails at signing time
 * instead of at join time. Merges approvals already riding on the request with
 * separately pasted ones; the returned list is what gets embedded under the
 * binding signature.
 */
export function validateMeshApprovals(
  request: Record<string, unknown>,
  approvals?: MeshApproval[]
): MeshApproval[] {
  const embedded = Array.isArray(request.approvals) ? (request.approvals as MeshApproval[]) : [];
  const merged = [...embedded, ...(approvals ?? [])];
  if (merged.length === 0) {
    return [];
  }
  const nowMs = Date.now();
  merged.forEach((approval, index) => {
    const record = approval as unknown as Record<string, unknown>;
    const label = `admin approval ${index + 1}`;
    if (record.format !== MESH_APPROVAL_FORMAT) {
      throw new Error(
        `${label} is not a ${MESH_APPROVAL_FORMAT} document; paste the signed approval, not the approval request`
      );
    }
    if (typeof record.signature !== 'string' || record.signature === '') {
      throw new Error(
        `${label} is not signed; approvals must be signed by an admin wallet first`
      );
    }
    if (
      typeof record.admin_wallet_public_key !== 'string'
      || record.admin_wallet_public_key === ''
    ) {
      throw new Error(`${label} has no admin wallet public key`);
    }
    if (record.admin_wallet_did !== hybridDid(record.admin_wallet_public_key)) {
      throw new Error(
        `${label} has an admin wallet did that does not match its public key`
      );
    }
    const covered: Record<string, unknown> = {
      mesh: request.mesh,
      node_id: request.node_id,
      public_key: request.public_key,
      role: request.role,
      binding_nonce: request.nonce
    };
    for (const [field, expected] of Object.entries(covered)) {
      if (record[field] !== expected) {
        throw new Error(
          `${label} does not cover this binding request (${field} differs); ask the admin to re-approve the current request`
        );
      }
    }
    if (typeof record.not_after_ms !== 'number' || record.not_after_ms <= nowMs) {
      throw new Error(`${label} is expired; ask the admin for a fresh approval`);
    }
  });
  return merged;
}

/**
 * Fills the wallet half from the login identity and signs the binding. Refuses
 * an already signed binding, because signing one twice hides a confused caller.
 * [approvals] are signed admin approvals for a wallet-locked mesh: they are
 * validated, then embedded under the binding signature.
 */
export function signMeshBinding(
  walletSecret: Uint8Array,
  request: MeshBinding,
  approvals?: MeshApproval[]
): { binding: MeshBinding; walletDid: string; message: string } {
  if (request.signature) {
    throw new Error('binding is already signed; sign the request, not a signed binding');
  }
  const embeddedApprovals = validateMeshApprovals(
    request as unknown as Record<string, unknown>,
    approvals
  );
  const identity = hybridLoginIdentity(walletSecret);
  const filled: MeshBinding = {
    ...request,
    format: request.format || MESH_BINDING_FORMAT,
    wallet_did: hybridDid(identity.publicKeyHex),
    wallet_public_key: identity.publicKeyHex,
    ...(embeddedApprovals.length > 0 ? { approvals: embeddedApprovals } : {})
  };
  const message = meshBindingSigningMessage(filled);
  const { signature } = signHybridLogin(walletSecret, message, MESH_BINDING_DOMAIN);
  return { binding: { ...filled, signature }, walletDid: filled.wallet_did, message };
}

/**
 * An admin wallet approving one privileged join (mesh wallet lock).
 *
 * Scoped to the binding's nonce, so an approval cannot be replayed against a
 * re-issued request for the same node.
 */
export interface MeshApproval {
  format: string;
  mesh: string;
  node_id: string;
  public_key: string;
  role: string;
  binding_nonce: number;
  admin_wallet_did: string;
  admin_wallet_public_key: string;
  issued_at_ms: number;
  not_after_ms: number;
  nonce?: number;
  signature?: string;
}

/** A wallet's standing permission for one node to rotate its own keys. */
export interface MeshRotationDelegation {
  format: string;
  mesh: string;
  node_id: string;
  wallet_did: string;
  wallet_public_key: string;
  max_rotations: number;
  issued_at_ms: number;
  not_after_ms: number;
  nonce?: number;
  signature?: string;
}

function unsignedMessage<T extends { signature?: string }>(artifact: T): string {
  const { signature: _signature, ...rest } = artifact;
  return canonicalJson(rest as Record<string, unknown>);
}

export function signMeshApproval(
  walletSecret: Uint8Array,
  request: MeshApproval
): { approval: MeshApproval; adminDid: string; message: string } {
  if (request.signature) {
    throw new Error('approval is already signed; sign the request, not a signed approval');
  }
  const identity = hybridLoginIdentity(walletSecret);
  const filled: MeshApproval = {
    ...request,
    format: request.format || MESH_APPROVAL_FORMAT,
    admin_wallet_did: hybridDid(identity.publicKeyHex),
    admin_wallet_public_key: identity.publicKeyHex
  };
  const message = unsignedMessage(filled);
  const { signature } = signHybridLogin(walletSecret, message, MESH_APPROVAL_DOMAIN);
  return { approval: { ...filled, signature }, adminDid: filled.admin_wallet_did, message };
}

export function signMeshRotation(
  walletSecret: Uint8Array,
  request: MeshRotationDelegation
): { delegation: MeshRotationDelegation; walletDid: string; message: string } {
  if (request.signature) {
    throw new Error('delegation is already signed; sign the request, not a signed delegation');
  }
  const identity = hybridLoginIdentity(walletSecret);
  const filled: MeshRotationDelegation = {
    ...request,
    format: request.format || MESH_ROTATION_FORMAT,
    wallet_did: hybridDid(identity.publicKeyHex),
    wallet_public_key: identity.publicKeyHex
  };
  const message = unsignedMessage(filled);
  const { signature } = signHybridLogin(walletSecret, message, MESH_ROTATION_DOMAIN);
  return { delegation: { ...filled, signature }, walletDid: filled.wallet_did, message };
}

export type MeshArtifact = MeshBinding | MeshApproval | MeshRotationDelegation;

/**
 * Signs whichever mesh artifact was pasted: a plain binding, an admin approval,
 * or a rotation delegation. The operator does not have to know which method to
 * call, and an unknown format fails loudly instead of signing the wrong domain.
 * [approvals] only applies to a binding: signed admin approvals to embed under
 * the binding signature.
 */
export function signMeshArtifact(
  walletSecret: Uint8Array,
  request: Record<string, unknown>,
  approvals?: MeshApproval[]
): { artifact: MeshArtifact; format: string; signedBy: string } {
  const format = String(request.format ?? '');
  if (format === MESH_APPROVAL_FORMAT) {
    const { approval, adminDid } = signMeshApproval(walletSecret, request as unknown as MeshApproval);
    return { artifact: approval, format, signedBy: adminDid };
  }
  if (format === MESH_ROTATION_FORMAT) {
    const { delegation, walletDid } = signMeshRotation(
      walletSecret,
      request as unknown as MeshRotationDelegation
    );
    return { artifact: delegation, format, signedBy: walletDid };
  }
  if (format === MESH_BINDING_FORMAT || format === '') {
    const { binding, walletDid } = signMeshBinding(
      walletSecret,
      request as unknown as MeshBinding,
      approvals
    );
    return { artifact: binding, format: binding.format, signedBy: walletDid };
  }
  throw new Error(`unknown mesh artifact format: ${format}`);
}
