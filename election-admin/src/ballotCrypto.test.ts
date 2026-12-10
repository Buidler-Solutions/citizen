import { describe, expect, it } from 'vitest';

import { decryptBallot, generateElectionKeyPair } from './ballotCrypto';

// Import the voter-side encryptor from the civic-voting dApp so the two
// implementations are proven compatible: what the dApp encrypts must be
// exactly what the console decrypts.
import { encryptBallot } from '../../civic-voting/src/ballotCrypto';

const SELECTIONS = [
  { race_id: 'mayor', candidate_ids: ['m1'] },
  { race_id: 'councilor', candidate_ids: ['c2', 'c5'] },
];

describe('post-quantum ballot encryption', () => {
  it('round-trips selections through the hybrid X25519 + ML-KEM-768 wrap', () => {
    const keyPair = generateElectionKeyPair();
    const ballot = encryptBallot(SELECTIONS, keyPair, 'elec-2026');

    expect(ballot.kem_algorithm).toBe('x25519-mlkem768-hkdfsha256-xchacha20poly1305');
    expect(ballot.wrap_version).toBe(2);
    expect(ballot.epk).toMatch(/^[0-9a-f]{64}$/);
    expect(ballot.wrapped_dek).toMatch(/^[0-9a-f]+$/);
    expect(ballot.wrapped_dek.length).toBe((1 + 24 + 1088 + 32 + 16) * 2);

    const decrypted = decryptBallot(ballot, keyPair);
    expect(decrypted).toEqual(SELECTIONS);
  });

  it('binds the wrap context to the election and tally reader', () => {
    const keyPair = generateElectionKeyPair();
    const ballot = encryptBallot(SELECTIONS, keyPair, 'elec-2026');
    expect(ballot.wrap_context).toBe(`elec-2026:${ballot.reader_id}`);
    expect(ballot.reader_id).toBe(`did:key:x25519:${keyPair.x25519PublicKeyHex}`);

    const tampered = { ...ballot, wrap_context: `elec-other:${ballot.reader_id}` };
    expect(() => decryptBallot(tampered, keyPair)).toThrow();
  });

  it('refuses ballots wrapped for a different tally keyring', () => {
    const electionKeys = generateElectionKeyPair();
    const otherKeys = generateElectionKeyPair();
    const ballot = encryptBallot(SELECTIONS, otherKeys, 'elec-2026');
    expect(() => decryptBallot(ballot, electionKeys)).toThrow();
  });

  it('refuses tampered ciphertext and wrapped DEK', () => {
    const keyPair = generateElectionKeyPair();
    const ballot = encryptBallot(SELECTIONS, keyPair, 'elec-2026');

    const bytes = atob(ballot.enc_ballot);
    const flipped = String.fromCharCode(bytes.charCodeAt(0) ^ 1) + bytes.slice(1);
    const tamperedBallot = { ...ballot, enc_ballot: btoa(flipped) };
    expect(() => decryptBallot(tamperedBallot, keyPair)).toThrow();

    const tamperedDek = {
      ...ballot,
      wrapped_dek: ballot.wrapped_dek.slice(0, -2) + (ballot.wrapped_dek.endsWith('00') ? 'ff' : '00'),
    };
    expect(() => decryptBallot(tamperedDek, keyPair)).toThrow();
  });

  it('pins the KEM algorithm and wrap version', () => {
    const keyPair = generateElectionKeyPair();
    const ballot = encryptBallot(SELECTIONS, keyPair, 'elec-2026');

    expect(() =>
      decryptBallot({ ...ballot, kem_algorithm: 'x25519-only' }, keyPair),
    ).toThrow(/unsupported ballot KEM algorithm/);
    expect(() => decryptBallot({ ...ballot, wrap_version: 1 }, keyPair)).toThrow(
      /unsupported ballot wrap version/,
    );
  });

  it('produces independent wraps per ballot (no DEK or nonce reuse)', () => {
    const keyPair = generateElectionKeyPair();
    const first = encryptBallot(SELECTIONS, keyPair, 'elec-2026');
    const second = encryptBallot(SELECTIONS, keyPair, 'elec-2026');
    expect(first.enc_ballot).not.toBe(second.enc_ballot);
    expect(first.wrapped_dek).not.toBe(second.wrapped_dek);
    expect(first.epk).not.toBe(second.epk);
  });
});
