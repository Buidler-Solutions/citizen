import React, { useState, useEffect, useCallback, useRef } from "react";
import QRCode from "qrcode";
import { generateElectionKeyPair, decryptBallot, tallyReaderId, BALLOT_KEM_ALGORITHM } from "./ballotCrypto";
import {
  createLinkSession,
  disconnectLinkSession,
  fetchLinkAccount,
  linkRequest,
  waitForLinkSession,
  walletAuthBaseUrl,
  type CitizenLinkSession,
} from "./citizenLink";
import { kycReaderDid, decryptKycHybrid, type KycWrappedSecret } from "./kycCrypto";
import { generateReaderKeyring, readerKeyringPublicKeys } from "./pqkem";
import { hasWebCrypto, randomUuid } from "./uuid";
import { authenticateWithWallet, normalizeSignerPublicKey, type LoginScheme } from "./walletLogin";
import { signAdminMessage } from "./adminSigning";

const LOOPBACK_HOSTS = new Set(["localhost", "127.0.0.1", "::1", "[::1]"]);

function pageHostIsLoopback(): boolean {
  if (typeof window === "undefined") return true;
  return LOOPBACK_HOSTS.has(window.location.hostname);
}

// The console is opened from a phone over the LAN as well as from the laptop.
// A configured loopback URL (VITE_NODE_URL=http://localhost:8091) would point the
// phone at itself, so on a LAN origin the same-origin proxy is used instead: the
// dev server forwards /api to the node.
function resolveNodeBase(configured: string | undefined): string {
  if (!configured) return "";
  try {
    const url = new URL(configured);
    if (LOOPBACK_HOSTS.has(url.hostname) && !pageHostIsLoopback()) return "";
    return configured.replace(/\/+$/, "");
  } catch {
    return "";
  }
}

function resolveExplorerBase(): string {
  if (typeof window === "undefined") return "http://localhost:8885";
  return `http://${window.location.hostname}:8885`;
}

const NODE_BASE = resolveNodeBase(import.meta.env.VITE_NODE_URL as string | undefined);

const ELECTION_KEY_PREFIX = "citizen.election.tallykey.";
const KYC_KEY_STORAGE = "citizen.kyc.encryptionkey";
const EXPLORER_BASE = resolveExplorerBase();

function explorerDataHashHref(hash: string): string {
  const normalized = hash.startsWith("sha256:") ? hash : `sha256:${hash}`;
  return `${EXPLORER_BASE}/data-hash?q=${encodeURIComponent(normalized)}`;
}

interface AdminStatus {
  is_admin: boolean;
  role: string | null;
  scope: string | null;
}

interface Candidate {
  candidate_id: string;
  name: string;
  party: string;
}

interface Race {
  race_id: string;
  title: string;
  seat_type: "single" | "multi";
  max_selections: number;
  candidates: Candidate[];
}

interface ElectionSummary {
  election_id: string;
  title: string | null;
  opened_at: number;
  opened_by: string;
  status: string;
  race_count: number;
}

type View = "builder" | "elections" | "voters" | "kyc" | "tally" | "admins";
type AuthState = "disconnected" | "connecting" | "checking" | "authorized" | "denied";

export default function App() {
  const [authState, setAuthState] = useState<AuthState>("disconnected");
  const [walletDid, setWalletDid] = useState<string>("");
  const [loginScheme, setLoginScheme] = useState<LoginScheme | null>(null);
  const [loginNotice, setLoginNotice] = useState<string | null>(null);
  const [walletHybridKey, setWalletHybridKey] = useState<string | null>(null);
  const [adminStatus, setAdminStatus] = useState<AdminStatus | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [view, setView] = useState<View>("builder");
  const [elections, setElections] = useState<ElectionSummary[]>([]);
  const [page, setPage] = useState(1);
  const PAGE_SIZE = 25;
  const [success, setSuccess] = useState<React.ReactNode | null>(null);

  // Voter registration state
  const [voterDid, setVoterDid] = useState("");
  const [voterJurisdiction, setVoterJurisdiction] = useState("");
  const [voterPersonRef, setVoterPersonRef] = useState("");
  const [registering, setRegistering] = useState(false);
  const [registeredVoters, setRegisteredVoters] = useState<any[]>([]);
  const [revokingVoterDid, setRevokingVoterDid] = useState<string | null>(null);

  // KYC state
  const [kycSubmissions, setKycSubmissions] = useState<any[]>([]);
  const [kycJurisdictionInput, setKycJurisdictionInput] = useState("");
  const [kycPersonRefInput, setKycPersonRefInput] = useState("");
  const [approvingDid, setApprovingDid] = useState<string | null>(null);
  const [decryptedKyc, setDecryptedKyc] = useState<Record<string, { full_name: string; address: string }>>({});
  const [decryptingDid, setDecryptingDid] = useState<string | null>(null);

  // Tally state
  const [tallyElectionId, setTallyElectionId] = useState("");
  const [tallyResult, setTallyResult] = useState<any>(null);
  const [tallying, setTallying] = useState(false);

  // Builder state
  const [electionId, setElectionId] = useState("");
  const [electionTitle, setElectionTitle] = useState("");
  const [races, setRaces] = useState<Race[]>([]);
  const [submitting, setSubmitting] = useState(false);

  // Admin management state (smart contract powered)
  const [adminList, setAdminList] = useState<any[]>([]);
  const [newAdminDid, setNewAdminDid] = useState("");
  const [newAdminHybridKey, setNewAdminHybridKey] = useState("");
  const [newAdminRole, setNewAdminRole] = useState("election-commissioner");
  const [newAdminScope, setNewAdminScope] = useState("national");
  const [adminActionPending, setAdminActionPending] = useState(false);

  const isAdmin = authState === "authorized" && adminStatus?.is_admin === true;

  type WalletTransport = {
    kind: "extension" | "mobile";
    getSigner: () => Promise<{ did: string }>;
    signPayload: (payload: Record<string, unknown>) => Promise<string>;
    // Signs a challenge (login or admin) through this transport, so admin
    // actions do not require the browser extension.
    signChallenge: (
      message: string,
      scheme: LoginScheme,
      domain: string,
    ) => Promise<string>;
    close?: () => Promise<void>;
  };
  const transportRef = useRef<WalletTransport | null>(null);
  const mobileSessionRef = useRef<CitizenLinkSession | null>(null);
  const [mobileQr, setMobileQr] = useState<string | null>(null);
  const [mobileUri, setMobileUri] = useState<string | null>(null);

  // ── Wallet connection + admin verification ───────────────────

  const loginWithRelay = useCallback(
    async (params: {
      did: string;
      verifyingKey: string;
      loginPublicKeyHex?: string | null;
      loginPublicKeyUnavailable?: string | null;
      signChallenge: (message: string, scheme: LoginScheme) => Promise<string>;
    }) => {
      setLoginNotice(null);
      try {
        const result = await authenticateWithWallet({
          relayBaseUrl: walletAuthBaseUrl(),
          domain: window.location.host,
          uri: `${window.location.origin}/admin`,
          signerDid: params.did,
          verifyingKey: params.verifyingKey,
          loginPublicKeyHex: params.loginPublicKeyHex,
          loginPublicKeyUnavailable: params.loginPublicKeyUnavailable,
          signChallenge: params.signChallenge,
        });
        setLoginScheme(result.scheme);
        if (result.classicalReason) {
          setLoginNotice(`Classical signature: ${result.classicalReason}.`);
        }
        return result;
      } catch (err) {
        setLoginScheme(null);
        setLoginNotice(
          `Wallet auth relay login failed: ${err instanceof Error ? err.message : String(err)}`,
        );
        return null;
      }
    },
    [],
  );

  const connectWallet = useCallback(async () => {
    setAuthState("connecting");
    setError(null);
    const provider = (window as any).ctzn ?? (window as any).citizen;
    if (!provider) {
      setError("Citizen wallet extension not found. Install the Citizen wallet and try again.");
      setAuthState("disconnected");
      return;
    }
    try {
      const signer = await Promise.race([
        provider.request({ method: "ctzn_getCitizenSigner" }),
        new Promise<null>((_, reject) => setTimeout(() => reject(new Error("timeout")), 8000)),
      ]);
      if (!signer) {
        setError("Wallet returned no signer identity.");
        setAuthState("disconnected");
        return;
      }
      const did = signer.did ?? signer.signer ?? signer.address;
      if (!did) {
        setError("Wallet returned no DID.");
        setAuthState("disconnected");
        return;
      }
      transportRef.current = {
        kind: "extension",
        getSigner: async () => ({ did }),
        signChallenge: async (message, scheme, domain) => {
          const activeProvider = (window as any).ctzn ?? (window as any).citizen;
          if (!activeProvider) throw new Error("Wallet extension disconnected.");
          const result = await activeProvider.request({
            method: "ctzn_signAuthChallenge",
            params: [{ message, scheme, domain }],
          });
          const signature = result?.signature ?? result?.result?.signature;
          return typeof signature === "string" ? signature : "";
        },
        signPayload: async (payload) => {
          const activeProvider = (window as any).ctzn ?? (window as any).citizen;
          if (!activeProvider) throw new Error("Wallet extension disconnected.");
          const result = await activeProvider.request({
            method: "ctzn_signCitizenTx",
            params: [payload],
          });
          const signature = result?.signature ?? result;
          if (typeof signature !== "string" || !signature) {
            throw new Error("Wallet extension returned no signature.");
          }
          return signature;
        },
      };
      await authorizeDid(did);

      const verifyingKey = normalizeSignerPublicKey(
        (signer as { verifyingKey?: string; verifyingKeyHex?: string }).verifyingKey
          ?? (signer as { verifyingKeyHex?: string }).verifyingKeyHex,
      );
      if (verifyingKey) {
        const extensionHybridKey =
          (signer as { loginPublicKeyHex?: string | null }).loginPublicKeyHex ?? null;
        setWalletHybridKey(extensionHybridKey);
        await loginWithRelay({
          did,
          verifyingKey,
          loginPublicKeyHex: extensionHybridKey,
          signChallenge: async (message, scheme) => {
            const activeProvider = (window as any).ctzn ?? (window as any).citizen;
            if (!activeProvider) throw new Error("Wallet extension disconnected.");
            const result = await activeProvider.request({
              method: "ctzn_signAuthChallenge",
              params: [{ message, scheme }],
            });
            return typeof result?.signature === "string" ? result.signature : "";
          },
        });
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to connect wallet.");
      setAuthState("disconnected");
    }
  }, [loginWithRelay]);

  const authorizeDid = useCallback(async (did: string) => {
    setWalletDid(did);
    setAuthState("checking");
    const res = await fetch(`${NODE_BASE}/api/v1/civic/admin/check/${encodeURIComponent(did)}`);
    if (!res.ok) {
      setError(`Admin verification failed (${res.status}).`);
      setAuthState("denied");
      return;
    }
    const status: AdminStatus = await res.json();
    setAdminStatus(status);
    if (status.is_admin) {
      setAuthState("authorized");
      await fetchElections();
      await ensureKycEncryptionKey(did);
    } else {
      setAuthState("denied");
    }
  }, []);

  const cancelMobile = useCallback(async () => {
    const session = mobileSessionRef.current;
    mobileSessionRef.current = null;
    setMobileQr(null);
    setMobileUri(null);
    if (session) await disconnectLinkSession(session);
    setAuthState("disconnected");
  }, []);

  const connectMobile = useCallback(async () => {
    setAuthState("connecting");
    setError(null);
    setMobileQr(null);
    setMobileUri(null);
    let session: CitizenLinkSession | null = null;
    try {
      session = await createLinkSession();
      mobileSessionRef.current = session;
      const qr = await QRCode.toDataURL(session.pairingUrl, { margin: 1, width: 240 });
      setMobileQr(qr);
      setMobileUri(session.pairingUrl);
      await waitForLinkSession(session, 180_000);
      const linkAccount = await fetchLinkAccount(session);
      const signer = (await linkRequest(session, "ctzn_getCitizenSigner", [])) as {
        did?: string;
        signer?: string;
        address?: string;
        verifyingKey?: string;
      } | null;
      const did = signer?.did ?? signer?.signer ?? signer?.address;
      if (!did) throw new Error("Mobile wallet returned no signer DID.");
      const activeSession = session;
      transportRef.current = {
        kind: "mobile",
        getSigner: async () => ({ did }),
        signChallenge: async (message, scheme, domain) => {
          const result = (await linkRequest(activeSession, "ctzn_signAuthChallenge", [
            { message, scheme, domain },
          ])) as { signature?: unknown } | null;
          return typeof result?.signature === "string" ? result.signature : "";
        },
        signPayload: async (payload) => {
          const result = (await linkRequest(activeSession, "ctzn_signCitizenTx", [payload])) as {
            signature?: unknown;
          } | null;
          const signature = result?.signature ?? result;
          if (typeof signature !== "string" || !signature) {
            throw new Error("Mobile wallet returned no signature.");
          }
          return signature;
        },
        close: () => disconnectLinkSession(activeSession),
      };
      setMobileQr(null);
      setMobileUri(null);
      await authorizeDid(did);

      const verifyingKey = normalizeSignerPublicKey(signer?.verifyingKey);
      if (verifyingKey) {
        setWalletHybridKey(linkAccount?.loginPublicKeyHex ?? null);
        await loginWithRelay({
          did,
          verifyingKey,
          loginPublicKeyHex: linkAccount?.loginPublicKeyHex ?? null,
          loginPublicKeyUnavailable: linkAccount?.loginPublicKeyUnavailable ?? null,
          signChallenge: async (message, scheme) => {
            const result = (await linkRequest(activeSession, "ctzn_signAuthChallenge", [
              { message, scheme },
            ])) as { signature?: unknown } | null;
            return typeof result?.signature === "string" ? result.signature : "";
          },
        });
      }
    } catch (err) {
      if (session) await disconnectLinkSession(session);
      mobileSessionRef.current = null;
      setMobileQr(null);
      setMobileUri(null);
      setAuthState("disconnected");
      setError(err instanceof Error ? err.message : "Mobile wallet pairing failed.");
    }
  }, []);

  // ── Fetch elections ──────────────────────────────────────────

  const fetchElections = useCallback(async () => {
    try {
      const res = await fetch(`${NODE_BASE}/api/v1/civic/elections`);
      if (!res.ok) throw new Error("Failed to fetch elections");
      const data = await res.json();
      setElections(data.elections ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Unknown error");
    }
  }, []);

  useEffect(() => {
    if (isAdmin) fetchElections();
  }, [isAdmin, fetchElections]);

  // ── Race builder helpers ─────────────────────────────────────

  const addRace = () => {
    setRaces((prev) => [
      ...prev,
      { race_id: "", title: "", seat_type: "single", max_selections: 1, candidates: [] },
    ]);
  };

  const removeRace = (idx: number) => {
    setRaces((prev) => prev.filter((_, i) => i !== idx));
  };

  const updateRace = (idx: number, field: keyof Race, value: any) => {
    setRaces((prev) =>
      prev.map((r, i) => {
        if (i !== idx) return r;
        const updated = { ...r, [field]: value };
        if (field === "seat_type") {
          updated.max_selections = value === "single" ? 1 : prev[idx].max_selections || 12;
        }
        return updated;
      }),
    );
  };

  const addCandidate = (raceIdx: number) => {
    setRaces((prev) =>
      prev.map((r, i) => {
        if (i !== raceIdx) return r;
        return { ...r, candidates: [...r.candidates, { candidate_id: "", name: "", party: "" }] };
      }),
    );
  };

  const removeCandidate = (raceIdx: number, candIdx: number) => {
    setRaces((prev) =>
      prev.map((r, i) => {
        if (i !== raceIdx) return r;
        return { ...r, candidates: r.candidates.filter((_, j) => j !== candIdx) };
      }),
    );
  };

  const updateCandidate = (raceIdx: number, candIdx: number, field: keyof Candidate, value: string) => {
    setRaces((prev) =>
      prev.map((r, i) => {
        if (i !== raceIdx) return r;
        return {
          ...r,
          candidates: r.candidates.map((c, j) => (j === candIdx ? { ...c, [field]: value } : c)),
        };
      }),
    );
  };

  // ── Validation ───────────────────────────────────────────────

  const validateElection = (): string | null => {
    if (!electionId.trim()) return "Election ID is required";
    if (!electionTitle.trim()) return "Election title is required";
    if (races.length === 0) return "At least one race is required";
    for (let i = 0; i < races.length; i++) {
      const r = races[i];
      if (!r.race_id.trim()) return `Race ${i + 1}: race_id is required`;
      if (!r.title.trim()) return `Race ${i + 1}: title is required`;
      if (r.candidates.length < 2) return `Race "${r.title}": needs at least 2 candidates`;
      for (let j = 0; j < r.candidates.length; j++) {
        const c = r.candidates[j];
        if (!c.candidate_id.trim()) return `Race "${r.title}", candidate ${j + 1}: ID is required`;
        if (!c.name.trim()) return `Race "${r.title}", candidate ${j + 1}: name is required`;
      }
    }
    const raceIds = races.map((r) => r.race_id);
    if (new Set(raceIds).size !== raceIds.length) return "Duplicate race_id values detected";
    return null;
  };

  // ── Sign entry with wallet private key ───────────────────────

  const signEntry = async (entryData: Record<string, any>, authorOverride?: string): Promise<string> => {
    const signingPayload = {
      entry_id: entryData.entry_id,
      namespace: entryData.namespace,
      action: entryData.action,
      object_id: entryData.object_id,
      payload: entryData.payload,
      author: authorOverride ?? walletDid,
      timestamp: entryData.timestamp,
    };
    const transport = transportRef.current;
    if (transport) {
      return transport.signPayload(signingPayload);
    }
    const provider = (window as any).ctzn ?? (window as any).citizen;
    if (!provider) throw new Error("Wallet not connected");
    const result = await provider.request({
      method: "ctzn_signCitizenTx",
      params: [signingPayload],
    });
    return result?.signature ?? result ?? "unsigned";
  };

  // ── Submit entry helper ─────────────────────────────────────
  const submitEntry = async (entryData: Record<string, any>): Promise<void> => {
    const signature = await signEntry(entryData);
    const res = await fetch(`${NODE_BASE}/api/v1/entries/submit`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ ...entryData, signature }),
    });
    if (!res.ok) {
      const body = await res.text();
      throw new Error(`Submission failed (${res.status}): ${body}`);
    }
  };

  // ── Smart contract admin management ──────────────────────────

  // Admin actions are signed over the contract domain. When the wallet holds a
  // post-quantum key the signature is hybrid, so forging an assign_admin with a
  // quantum computer is not enough to escalate privilege.
  const signAuthMessage = async (message: string): Promise<string> => {
    const transport = transportRef.current;
    const useHybrid = Boolean(walletHybridKey);
    if (transport) {
      return signAdminMessage({
        message,
        hybrid: useHybrid,
        signChallenge: transport.signChallenge,
      });
    }
    // Fallback for a provider that was injected but not wired into a transport.
    const provider = (window as any).ctzn ?? (window as any).citizen;
    if (!provider) throw new Error("Wallet not connected");
    return signAdminMessage({
      message,
      hybrid: useHybrid,
      signChallenge: async (challengeMessage, scheme, domain) => {
        const result = await provider.request({
          method: "ctzn_signAuthChallenge",
          params: [{ message: challengeMessage, scheme, domain }],
        });
        const signature = result?.signature ?? result?.result?.signature;
        return typeof signature === "string" ? signature : "";
      },
    });
  };

  const executeAdminContract = async (params: Record<string, any>): Promise<any> => {
    const res = await fetch(`${NODE_BASE}/api/v1/modules/admin-registry/execute`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(params),
    });
    if (!res.ok) {
      const body = await res.text();
      throw new Error(`Contract execution failed (${res.status}): ${body}`);
    }
    return res.json();
  };

  const fetchAdmins = useCallback(async () => {
    try {
      const data = await executeAdminContract({ operation: "list_admins" });
      const result = data?.result ?? data;
      setAdminList(result?.admins ?? []);
    } catch {
      setAdminList([]);
    }
  }, []);

  const assignAdmin = async () => {
    if (!newAdminDid.trim()) {
      setError("Enter a DID to assign");
      return;
    }
    setAdminActionPending(true);
    setError(null);
    setSuccess(null);
    try {
      const message = `assign_admin:${newAdminDid}:${newAdminRole}:${newAdminScope}`;
      const sigHex = await signAuthMessage(message);
      const data = await executeAdminContract({
        operation: "assign_admin",
        admin_did: walletDid,
        admin_sig: sigHex,
        target_did: newAdminDid,
        role: newAdminRole,
        scope: newAdminScope,
        ...(walletHybridKey ? { admin_hybrid_public_key: walletHybridKey } : {}),
        ...(newAdminHybridKey.trim()
          ? { target_hybrid_public_key: newAdminHybridKey.trim().toLowerCase() }
          : {}),
      });
      const result = data?.result ?? data;
      if (result?.ok) {
        setSuccess(`Admin assigned: ${newAdminDid}`);
        setNewAdminDid("");
        setNewAdminHybridKey("");
        await fetchAdmins();
      } else {
        setError(result?.error || "Failed to assign admin");
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to assign admin");
    } finally {
      setAdminActionPending(false);
    }
  };

  const revokeAdmin = async (targetDid: string) => {
    setAdminActionPending(true);
    setError(null);
    setSuccess(null);
    try {
      const message = `revoke_admin:${targetDid}`;
      const sigHex = await signAuthMessage(message);
      const data = await executeAdminContract({
        operation: "revoke_admin",
        admin_did: walletDid,
        admin_sig: sigHex,
        target_did: targetDid,
        ...(walletHybridKey ? { admin_hybrid_public_key: walletHybridKey } : {}),
      });
      const result = data?.result ?? data;
      if (result?.ok) {
        setSuccess(`Admin revoked: ${targetDid}`);
        await fetchAdmins();
      } else {
        setError(result?.error || "Failed to revoke admin");
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to revoke admin");
    } finally {
      setAdminActionPending(false);
    }
  };

  const buildEncryptedEntry = (
    action: string,
    objectId: string,
    payload: Record<string, any>,
  ) => ({
    entry_id: randomUuid(),
    namespace: "civic.election",
    action,
    object_id: objectId,
    payload,
    author: walletDid,
    timestamp: Math.floor(Date.now() / 1000),
    privacy_flag: true,
    privacy_mode: "passphrase",
    payload_commitment: randomUuid(),
  });

  // ── Submit election ──────────────────────────────────────────
  // Opens the election shell, then submits each race and candidate
  // as individual encrypted on-chain transactions.

  const submitElection = async () => {
    const err = validateElection();
    if (err) { setError(err); return; }
    setSubmitting(true);
    setError(null);
    setSuccess(null);

    try {
      // 0. Generate the post-quantum election tally keyring (X25519 secret +
      // ML-KEM-768 seed). The private half stays in this browser; the public
      // half is published on-chain so voters can hybrid-wrap their ballots.
      const keyPair = generateElectionKeyPair();
      localStorage.setItem(
        ELECTION_KEY_PREFIX + electionId.trim(),
        JSON.stringify({
          x25519SecretKeyHex: keyPair.x25519SecretKeyHex,
          mlkemSeedHex: keyPair.mlkemSeedHex,
        }),
      );

      // 1. OPEN_ELECTION with empty races + PQ tally public keys
      const openEntry = buildEncryptedEntry(
        "OPEN_ELECTION",
        electionId.trim(),
        {
          title: electionTitle.trim(),
          races: [],
          tally_kem_algorithm: BALLOT_KEM_ALGORITHM,
          tally_x25519_public_key: keyPair.x25519PublicKeyHex,
          tally_mlkem_public_key: keyPair.mlkemPublicKeyHex,
          tally_reader_id: tallyReaderId(keyPair.x25519PublicKeyHex),
        },
      );
      await submitEntry(openEntry);

      // 2. Submit each race as ADD_RACE
      for (const race of races) {
        const racePayload = {
          election_id: electionId.trim(),
          race: {
            race_id: race.race_id.trim(),
            title: race.title.trim(),
            seat_type: race.seat_type,
            max_selections: race.max_selections,
            candidates: [],
          },
        };
        const raceEntry = buildEncryptedEntry(
          "ADD_RACE",
          electionId.trim(),
          racePayload,
        );
        await submitEntry(raceEntry);

        // 3. Submit each candidate as ADD_CANDIDATE
        for (const cand of race.candidates) {
          const candPayload = {
            election_id: electionId.trim(),
            race_id: race.race_id.trim(),
            candidate: {
              candidate_id: cand.candidate_id.trim(),
              name: cand.name.trim(),
              party: cand.party.trim(),
            },
          };
          const candEntry = buildEncryptedEntry(
            "ADD_CANDIDATE",
            electionId.trim(),
            candPayload,
          );
          await submitEntry(candEntry);
        }
      }

      const totalCandidates = races.reduce((s, r) => s + r.candidates.length, 0);
      setSuccess(
        `Election "${electionId}" opened. ${races.length} race${races.length !== 1 ? "s" : ""} and ${totalCandidates} candidate${totalCandidates !== 1 ? "s" : ""} recorded on-chain.`,
      );
      setElectionId("");
      setElectionTitle("");
      setRaces([]);
      await fetchElections();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Unknown error");
    } finally {
      setSubmitting(false);
    }
  };

  // ── Close election ───────────────────────────────────────────

  const closeElection = async (id: string) => {
    setError(null);
    setSuccess(null);
    const entry = buildEncryptedEntry("CLOSE_ELECTION", id, {});
    try {
      await submitEntry(entry);
      setSuccess(`Election "${id}" closed.`);
      await fetchElections();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Unknown error");
    }
  };

  // ── Register voter ──────────────────────────────────────────

  const fetchRegisteredVoters = useCallback(async () => {
    try {
      const res = await fetch(`${NODE_BASE}/api/v1/civic/registry`);
      if (!res.ok) return;
      const body = await res.json();
      setRegisteredVoters(Array.isArray(body.voters) ? body.voters : []);
    } catch {
      // the registry list is informational; a registry read failure must not
      // break the rest of the console
    }
  }, []);

  const registerVoter = async () => {
    if (!voterDid.trim() || !voterJurisdiction.trim() || !voterPersonRef.trim()) return;
    setRegistering(true);
    setError(null);
    setSuccess(null);

    const jurisdictionPath = voterJurisdiction.split("/").map((s) => s.trim()).filter(Boolean);
    if (jurisdictionPath.length === 0) {
      setError("Jurisdiction path cannot be empty");
      setRegistering(false);
      return;
    }

    const entry = {
      entry_id: randomUuid(),
      namespace: "civic.registry",
      action: "REGISTER_VOTER",
      object_id: voterDid.trim(),
      payload: {
        voter_did: voterDid.trim(),
        jurisdiction_path: jurisdictionPath,
        // Attested enrolment: the registrar vouches for the person in place of
        // an identity document, and this reference is what links every wallet
        // the person holds to a single ballot.
        person_ref: voterPersonRef.trim(),
        registered_by: walletDid,
        registered_at: new Date().toISOString(),
      },
      author: walletDid,
      timestamp: Math.floor(Date.now() / 1000),
      privacy_flag: false,
      privacy_mode: "none",
    };

    try {
      const signature = await signEntry(entry);
      await fetch(`${NODE_BASE}/api/v1/entries/submit`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ...entry, signature }),
      }).then(async (res) => {
        if (!res.ok) throw new Error(`Registration failed (${res.status}): ${await res.text()}`);
      });
      setSuccess(`Voter ${voterDid} attested at ${jurisdictionPath.join(" / ")}.`);
      setVoterDid("");
      setVoterJurisdiction("");
      setVoterPersonRef("");
      await fetchRegisteredVoters();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Unknown error");
    } finally {
      setRegistering(false);
    }
  };

  const revokeVoter = async (did: string) => {
    setError(null);
    setSuccess(null);
    setRevokingVoterDid(did);
    const entry = {
      entry_id: randomUuid(),
      namespace: "civic.registry",
      action: "REVOKE_VOTER",
      object_id: did,
      payload: { voter_did: did },
      author: walletDid,
      timestamp: Math.floor(Date.now() / 1000),
    };
    try {
      const signature = await signEntry(entry);
      await fetch(`${NODE_BASE}/api/v1/entries/submit`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ...entry, signature }),
      }).then(async (res) => {
        if (!res.ok) throw new Error(`Revocation failed (${res.status}): ${await res.text()}`);
      });
      setSuccess(`Voter ${did} revoked; their wallets can no longer vote.`);
      await fetchRegisteredVoters();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Unknown error");
    } finally {
      setRevokingVoterDid(null);
    }
  };

  // ── KYC encryption key management ─────────────────────────────

  const ensureKycEncryptionKey = useCallback(async (did: string) => {
    try {
      type StoredHybridKeys = {
        x25519PublicKeyHex: string;
        x25519PrivateKeyHex: string;
        mlkemSeedHex: string;
        mlkemPublicKeyHex: string;
      };
      const stored = localStorage.getItem(KYC_KEY_STORAGE);
      let keys: StoredHybridKeys;
      const parsed = stored ? JSON.parse(stored) : null;
      if (parsed?.x25519PublicKeyHex && parsed?.x25519PrivateKeyHex && parsed?.mlkemSeedHex && parsed?.mlkemPublicKeyHex) {
        keys = parsed;
      } else {
        const keyring = generateReaderKeyring();
        const publics = readerKeyringPublicKeys(keyring);
        keys = {
          x25519PublicKeyHex: publics.x25519PublicKeyHex,
          x25519PrivateKeyHex: Array.from(keyring.x25519SecretKey).map((b) => b.toString(16).padStart(2, "0")).join(""),
          mlkemSeedHex: publics.mlkemPrivateKeyHex,
          mlkemPublicKeyHex: publics.mlkemPublicKeyHex,
        };
        localStorage.setItem(KYC_KEY_STORAGE, JSON.stringify(keys));
      }
      const entry = {
        entry_id: randomUuid(),
        namespace: "civic.admin",
        action: "SET_KYC_PUBLIC_KEY",
        object_id: "kyc-encryption-key",
        payload: {
          kyc_encryption_public_key: keys.x25519PublicKeyHex,
          kyc_mlkem_public_key: keys.mlkemPublicKeyHex,
          key_algorithm: "x25519",
          mlkem_key_algorithm: "mlkem768",
        },
        author: did,
        timestamp: Math.floor(Date.now() / 1000),
      };
      const signature = await signEntry(entry, did);
      const resp = await fetch(`${NODE_BASE}/api/v1/entries/submit`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ...entry, signature }),
      });
      if (!resp.ok) {
        const body = await resp.text();
        setError(`Failed to publish KYC encryption key (${resp.status}): ${body}`);
      }
    } catch (err) {
      setError(`KYC encryption key setup failed: ${err instanceof Error ? err.message : "unknown"}`);
    }
  }, []);

  const decryptKycEntry = useCallback(async (encryptedData: {
    ciphertext_hex?: string; nonce_hex?: string;
    hybrid_author_x25519_public_key?: string;
    wrap_context?: string;
    key_wrapped_secrets?: KycWrappedSecret[];
  } | null): Promise<{ full_name: string; address: string } | null> => {
    if (!encryptedData?.ciphertext_hex || !encryptedData?.nonce_hex
        || !encryptedData?.hybrid_author_x25519_public_key
        || !encryptedData?.key_wrapped_secrets) {
      console.error('[decryptKycEntry] missing fields:', {
        has_ct: !!encryptedData?.ciphertext_hex,
        has_nonce: !!encryptedData?.nonce_hex,
        has_author_key: !!encryptedData?.hybrid_author_x25519_public_key,
        has_wrapped: !!encryptedData?.key_wrapped_secrets,
      });
      return null;
    }
    const stored = localStorage.getItem(KYC_KEY_STORAGE);
    if (!stored) {
      console.error('[decryptKycEntry] no key in localStorage');
      return null;
    }
    try {
      const keyData = JSON.parse(stored);
      const x25519PublicKeyHex: string | undefined = keyData.x25519PublicKeyHex ?? keyData.publicKeyHex;
      const x25519PrivateKeyHex: string | undefined = keyData.x25519PrivateKeyHex ?? keyData.privateKeyHex;
      if (!x25519PrivateKeyHex || !x25519PublicKeyHex) {
        console.error('[decryptKycEntry] old key format in localStorage, missing x25519 keys');
        return null;
      }
      const adminReaderDid = kycReaderDid(x25519PublicKeyHex);
      const matching = encryptedData.key_wrapped_secrets.find((s) => s.reader_id === adminReaderDid);
      if (!matching) {
        console.error('[decryptKycEntry] no wrapped secret for admin reader DID:', adminReaderDid,
          'available readers:', encryptedData.key_wrapped_secrets.map((s) => s.reader_id));
      }
      const hybridOptions = keyData.mlkemSeedHex
        ? { mlkemSeedHex: keyData.mlkemSeedHex, wrapContext: encryptedData.wrap_context ?? "" }
        : undefined;
      if (hybridOptions && !hybridOptions.wrapContext) {
        console.error('[decryptKycEntry] hybrid wrap without wrap_context; hybrid decryption will be skipped');
      }
      return await decryptKycHybrid(
        encryptedData.ciphertext_hex,
        encryptedData.nonce_hex,
        encryptedData.hybrid_author_x25519_public_key,
        encryptedData.key_wrapped_secrets,
        adminReaderDid,
        x25519PrivateKeyHex,
        hybridOptions && hybridOptions.wrapContext ? hybridOptions : undefined,
      );
    } catch {
      return null;
    }
  }, []);

  // ── KYC management ──────────────────────────────────────────

  const fetchKycSubmissions = useCallback(async () => {
    try {
      const res = await fetch(`${NODE_BASE}/api/v1/identity/kyc`);
      if (!res.ok) throw new Error("Failed to fetch KYC");
      const data = await res.json();
      const submissions = data.submissions ?? [];
      const carryOver: Record<string, { full_name: string; address: string }> = {};
      for (const s of submissions) {
        if (decryptedKyc[s.did]) {
          carryOver[s.did] = decryptedKyc[s.did];
        }
      }
      setDecryptedKyc(carryOver);
      setKycSubmissions(submissions);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Unknown error");
    }
  }, [decryptedKyc]);

  const handleDecryptKyc = useCallback(async (did: string, encryptedData: {
    ciphertext_hex?: string; nonce_hex?: string;
    hybrid_author_x25519_public_key?: string;
    wrap_context?: string;
    key_wrapped_secrets?: KycWrappedSecret[];
  } | null) => {
    if (!encryptedData?.ciphertext_hex || !encryptedData?.nonce_hex
        || !encryptedData?.hybrid_author_x25519_public_key
        || !encryptedData?.key_wrapped_secrets) {
      setError("No encrypted payload available for this submission.");
      return;
    }
    setDecryptingDid(did);
    setError(null);
    try {
      const result = await decryptKycEntry(encryptedData);
      if (result) {
        setDecryptedKyc((prev) => ({ ...prev, [did]: result }));
      } else {
        setError(`Failed to decrypt KYC for ${did.slice(0, 30)}… — check that the admin encryption key matches.`);
      }
    } catch {
      setError(`Decryption error for ${did.slice(0, 30)}…`);
    } finally {
      setDecryptingDid(null);
    }
  }, [decryptKycEntry]);

  const approveKyc = async (did: string, jurisdictionPath: string, personRef: string) => {
    setError(null);
    setSuccess(null);
    setApprovingDid(did);
    const entryId = randomUuid();
    const payload: Record<string, unknown> = {
      jurisdiction_path: jurisdictionPath.split("/").map((s) => s.trim()).filter(Boolean),
      // The registrar-issued person reference is what makes one verified
      // person equal to one vote, independent of how many wallets they hold.
      person_ref: personRef.trim(),
    };
    const entry = {
      entry_id: entryId,
      namespace: "identity.kyc",
      action: "APPROVE_KYC",
      object_id: did,
      payload,
      author: walletDid,
      timestamp: Math.floor(Date.now() / 1000),
    };
    try {
      const signature = await signEntry(entry);
      const resp = await fetch(`${NODE_BASE}/api/v1/entries/submit`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ...entry, signature }),
      });
      const body = await resp.json();
      if (!resp.ok) throw new Error(`Approval failed (${resp.status}): ${JSON.stringify(body)}`);

      const blockHeight = body?.receipt?.finality?.block_height;
      const blockHash = body?.receipt?.finality?.block_hash;
      const receiptId = body?.receipt?.receipt_id;
      const explorerHref = blockHash ? explorerDataHashHref(blockHash) : null;
      setSuccess(
        <div>
          <div style={{ fontWeight: 600, marginBottom: 4 }}>✅ KYC approved for {did}</div>
          <div style={{ fontSize: "0.8rem", lineHeight: 1.6 }}>
            {receiptId && <div>Receipt: <code>{receiptId}</code></div>}
            <div>Entry ID: <code>{entryId}</code></div>
            {blockHeight != null && <div>Block #{blockHeight}</div>}
            {blockHash && <div>Tx Hash: <code>{blockHash}</code></div>}
            {explorerHref && (
              <div>
                <a href={explorerHref} target="_blank" rel="noreferrer" style={{ color: "inherit", fontWeight: 600 }}>
                  View on Explorer →
                </a>
              </div>
            )}
          </div>
        </div>
      );
      setKycJurisdictionInput("");
      setKycPersonRefInput("");
      await fetchKycSubmissions();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Unknown error");
    } finally {
      setApprovingDid(null);
    }
  };

  const revokeKyc = async (did: string) => {
    setError(null);
    setSuccess(null);
    const entry = {
      entry_id: randomUuid(),
      namespace: "identity.kyc",
      action: "REVOKE_KYC",
      object_id: did,
      payload: {},
      author: walletDid,
      timestamp: Math.floor(Date.now() / 1000),
    };
    try {
      const signature = await signEntry(entry);
      await fetch(`${NODE_BASE}/api/v1/entries/submit`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ...entry, signature }),
      }).then(async (res) => {
        if (!res.ok) throw new Error(`Revocation failed (${res.status}): ${await res.text()}`);
      });
      setSuccess(`KYC revoked for ${did}.`);
      await fetchKycSubmissions();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Unknown error");
    }
  };

  // ── Encrypted tally decryption ──────────────────────────────

  const decryptTally = async () => {
    if (!tallyElectionId.trim()) return;
    setTallying(true);
    setError(null);
    setTallyResult(null);

    try {
      const res = await fetch(`${NODE_BASE}/api/v1/civic/elections/${encodeURIComponent(tallyElectionId.trim())}/ballots`);
      if (!res.ok) throw new Error(`Failed to fetch ballots (${res.status})`);
      const data = await res.json();
      const ballots = data.ballots ?? [];

      const keyStorage = localStorage.getItem(ELECTION_KEY_PREFIX + tallyElectionId.trim());
      if (!keyStorage) {
        throw new Error("No tally keyring found for this election. You may not be the election admin who created it.");
      }
      const keyData = JSON.parse(keyStorage);
      if (!keyData.x25519SecretKeyHex || !keyData.mlkemSeedHex) {
        throw new Error(
          "The stored tally key is not a post-quantum keyring. Elections opened before the hybrid wrap rollout cannot be tallied here.",
        );
      }

      const tallyByRace: Record<string, Record<string, number>> = {};
      let decryptedCount = 0;
      let failedCount = 0;

      for (const ballot of ballots) {
        const p = ballot.payload;
        if (p.enc_ballot && p.wrapped_dek && p.epk) {
          try {
            const selections = decryptBallot(
              {
                enc_ballot: p.enc_ballot,
                epk: p.epk,
                wrapped_dek: p.wrapped_dek,
                wrap_context: p.wrap_context,
                reader_id: p.reader_id,
                wrap_version: p.wrap_version,
                kem_algorithm: p.kem_algorithm,
              },
              keyData,
            ) as Array<{ race_id: string; candidate_ids: string[] }>;

            for (const sel of selections) {
              if (!tallyByRace[sel.race_id]) tallyByRace[sel.race_id] = {};
              for (const cid of sel.candidate_ids) {
                tallyByRace[sel.race_id][cid] = (tallyByRace[sel.race_id][cid] ?? 0) + 1;
              }
            }
            decryptedCount++;
          } catch {
            failedCount++;
          }
        } else if (p.selections) {
          for (const sel of p.selections) {
            if (!tallyByRace[sel.race_id]) tallyByRace[sel.race_id] = {};
            for (const cid of sel.candidate_ids) {
              tallyByRace[sel.race_id][cid] = (tallyByRace[sel.race_id][cid] ?? 0) + 1;
            }
          }
          decryptedCount++;
        }
      }

      setTallyResult({
        election_id: tallyElectionId.trim(),
        total_ballots: ballots.length,
        decrypted: decryptedCount,
        failed: failedCount,
        tally: tallyByRace,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Tally failed");
    } finally {
      setTallying(false);
    }
  };

  // ── Templates ────────────────────────────────────────────────

  const loadNationalTemplate = () => {
    setElectionId("elec-2028-national");
    setElectionTitle("2028 National and Local Elections");
    setRaces([
      {
        race_id: "president",
        title: "President",
        seat_type: "single",
        max_selections: 1,
        candidates: [
          { candidate_id: "cand-001", name: "Alyssa Ong", party: "Partido ng Pagbabago" },
          { candidate_id: "cand-002", name: "Bong Revilla Jr.", party: "Lakas-CMD" },
          { candidate_id: "cand-003", name: "Leni Robredo", party: "Liberal Party" },
        ],
      },
      {
        race_id: "senator",
        title: "Senator (Top 12)",
        seat_type: "multi",
        max_selections: 12,
        candidates: [
          { candidate_id: "sen-001", name: "Mark Villar", party: "Nacionalista" },
          { candidate_id: "sen-002", name: "Risa Hontiveros", party: "Akbayan" },
          { candidate_id: "sen-003", name: "Kiko Pangilinan", party: "Liberal" },
        ],
      },
    ]);
  };

  const loadLocalTemplate = () => {
    setElectionId("elec-2028-qc-local");
    setElectionTitle("2028 Quezon City Local Elections");
    setRaces([
      {
        race_id: "mayor",
        title: "Mayor",
        seat_type: "single",
        max_selections: 1,
        candidates: [
          { candidate_id: "mayor-001", name: "Joy Belmonte", party: "SB" },
          { candidate_id: "mayor-002", name: "Mike Defensor", party: "PFP" },
        ],
      },
      {
        race_id: "councilor-d1",
        title: "Councilor, District 1",
        seat_type: "multi",
        max_selections: 6,
        candidates: [
          { candidate_id: "cou-001", name: "Anna Reyes", party: "SB" },
          { candidate_id: "cou-002", name: "Bob Cruz", party: "PFP" },
          { candidate_id: "cou-003", name: "Cara Lim", party: "Independent" },
        ],
      },
    ]);
  };

  // ══════════════════════════════════════════════════════════════
  // GATE: Not authorized — wallet not connected or not admin
  // ══════════════════════════════════════════════════════════════

  if (authState === "disconnected" || authState === "connecting" || authState === "checking") {
    return (
      <div className="app">
        <div className="auth-gate">
          <div className="auth-card">
            <p className="eyebrow">Governance Administration</p>
            <h1>Election Admin Console</h1>
            <p className="lead">
              This console is restricted to authorized election administrators.
              Connect your Citizen wallet to verify your credentials.
            </p>
            {error && <div className="banner banner-error">{error}</div>}
            <div className="auth-actions">
              <button
                className="btn btn-primary btn-lg"
                onClick={connectWallet}
                disabled={authState !== "disconnected"}
              >
                {authState === "connecting"
                  ? "Connecting to wallet..."
                  : authState === "checking"
                    ? "Verifying admin credentials..."
                    : "Browser extension wallet"}
              </button>
              <button
                className="btn btn-ghost btn-lg"
                onClick={connectMobile}
                disabled={authState !== "disconnected"}
              >
                Mobile app (Citizen Link)
              </button>
            </div>
            {mobileQr && (
              <div className="mobile-link-panel">
                <p className="muted">
                  Scan this QR code with the Citizen mobile wallet, or paste the pairing URL.
                </p>
                <img src={mobileQr} alt="Citizen Link pairing QR code" />
                <p className="mono break-all">{mobileUri}</p>
                <p className="muted">
                  Waiting for the wallet to pair and approve the signer request...
                </p>
                <button className="btn btn-ghost btn-sm" onClick={cancelMobile}>
                  Cancel
                </button>
              </div>
            )}
          </div>
        </div>
      </div>
    );
  }

  if (authState === "denied") {
    return (
      <div className="app">
        <div className="auth-gate">
          <div className="auth-card auth-denied-card">
            <p className="eyebrow">Access Denied</p>
            <h1>Not Authorized</h1>
            <p className="lead">
              The connected wallet <span className="mono">{walletDid}</span> is not
              registered as an election admin.
            </p>
            <p className="muted">
              Only wallets assigned through the civic.admin namespace can access
              this console. Contact your governance administrator if you believe
              this is an error.
            </p>
            {error && <div className="banner banner-error">{error}</div>}
            <button
              className="btn btn-ghost"
              onClick={() => {
                const session = mobileSessionRef.current;
                mobileSessionRef.current = null;
                if (session) void disconnectLinkSession(session);
                transportRef.current = null;
                setAuthState("disconnected");
                setError(null);
              }}
            >
              Try Different Wallet
            </button>
          </div>
        </div>
      </div>
    );
  }

  // ══════════════════════════════════════════════════════════════
  // AUTHORIZED: Full admin console
  // ══════════════════════════════════════════════════════════════

  return (
    <div className="app">
      <header className="app-header">
        <div>
          <p className="eyebrow">Governance Administration</p>
          <h1>Election Admin Console</h1>
          <p className="lead">
            Configure elections with custom races and candidates.
          </p>
        </div>
        <div className="header-right">
          <div className="admin-info">
            <span className="status-badge open">ADMIN</span>
            <span className="admin-role">{adminStatus?.role}</span>
            <span
              className={`status-badge ${loginScheme === "citizen_hybrid_ed25519_mldsa65" ? "open" : "closed"}`}
              title={loginNotice ?? "Login signature scheme reported by the wallet auth relay"}
            >
              {loginScheme === "citizen_hybrid_ed25519_mldsa65"
                ? "PQ LOGIN"
                : loginScheme === null
                  ? "NO RELAY LOGIN"
                  : "CLASSICAL LOGIN"}
            </span>
            <span className="admin-did mono">{walletDid}</span>
          </div>
          <div className="view-toggle">
            <button
              className={`btn btn-sm ${view === "builder" ? "btn-primary" : "btn-ghost"}`}
              onClick={() => { setView("builder"); setPage(1); }}
            >
              Builder
            </button>
            <button
              className={`btn btn-sm ${view === "elections" ? "btn-primary" : "btn-ghost"}`}
              onClick={() => { setView("elections"); fetchElections(); setPage(1); }}
            >
              Active Elections ({elections.filter(e => e.status === "open").length})
            </button>
            <button
              className={`btn btn-sm ${view === "voters" ? "btn-primary" : "btn-ghost"}`}
              onClick={() => { setView("voters"); fetchRegisteredVoters(); setPage(1); }}
            >
              Voters
            </button>
            <button
              className={`btn btn-sm ${view === "kyc" ? "btn-primary" : "btn-ghost"}`}
              onClick={() => { setView("kyc"); fetchKycSubmissions(); setPage(1); }}
            >
              KYC ({kycSubmissions.filter(k => k.status === "submitted").length})
            </button>
            <button
              className={`btn btn-sm ${view === "tally" ? "btn-primary" : "btn-ghost"}`}
              onClick={() => { setView("tally"); setPage(1); }}
            >
              Tally
            </button>
            <button
              className={`btn btn-sm ${view === "admins" ? "btn-primary" : "btn-ghost"}`}
              onClick={() => { setView("admins"); fetchAdmins(); }}
            >
              Admins
            </button>
          </div>
        </div>
      </header>

      {!hasWebCrypto() && (
        <div className="banner banner-error">
          <strong>This origin has no WebCrypto.</strong> Browsers only expose it on
          loopback or HTTPS, so a plain-HTTP LAN address cannot set up KYC keys,
          decrypt ballots, or derive person references. Open the console at{" "}
          <code className="mono">http://localhost:{typeof window !== "undefined" ? window.location.port : ""}</code>{" "}
          on this machine; the phone only scans the QR code, it does not need the
          console.
        </div>
      )}

      {error && (
        <div className="banner banner-error">
          <strong>Error:</strong> {error}
          <button className="dismiss" onClick={() => setError(null)}>Dismiss</button>
        </div>
      )}

      {success && (
        <div className="banner banner-success">
          {success}
          <button className="dismiss" onClick={() => setSuccess(null)}>Dismiss</button>
        </div>
      )}

      {view === "builder" && (
        <div className="builder">
          <div className="templates">
            <span className="template-label">Quick Start:</span>
            <button className="btn btn-ghost btn-sm" onClick={loadNationalTemplate}>
              National Election Template
            </button>
            <button className="btn btn-ghost btn-sm" onClick={loadLocalTemplate}>
              Local Election Template
            </button>
            <button className="btn btn-ghost btn-sm" onClick={() => { setElectionId(""); setElectionTitle(""); setRaces([]); }}>
              Clear
            </button>
          </div>

          <div className="card">
            <h3>Election Details</h3>
            <div className="form-row">
              <label className="field">
                <span className="field-label">Election ID</span>
                <input
                  type="text"
                  value={electionId}
                  onChange={(e) => setElectionId(e.target.value)}
                  placeholder="elec-2028-national"
                  className="input mono"
                />
              </label>
              <label className="field field-grow">
                <span className="field-label">Election Title</span>
                <input
                  type="text"
                  value={electionTitle}
                  onChange={(e) => setElectionTitle(e.target.value)}
                  placeholder="2028 National and Local Elections"
                  className="input"
                />
              </label>
            </div>
          </div>

          {races.map((race, ri) => (
            <div key={ri} className="card race-builder">
              <div className="race-builder-header">
                <h4>Race {ri + 1}</h4>
                <button className="btn btn-danger btn-sm" onClick={() => removeRace(ri)}>
                  Remove Race
                </button>
              </div>
              <div className="form-row">
                <label className="field">
                  <span className="field-label">Race ID</span>
                  <input
                    type="text"
                    value={race.race_id}
                    onChange={(e) => updateRace(ri, "race_id", e.target.value)}
                    placeholder="president"
                    className="input mono"
                  />
                </label>
                <label className="field field-grow">
                  <span className="field-label">Race Title</span>
                  <input
                    type="text"
                    value={race.title}
                    onChange={(e) => updateRace(ri, "title", e.target.value)}
                    placeholder="President"
                    className="input"
                  />
                </label>
                <label className="field">
                  <span className="field-label">Seat Type</span>
                  <select
                    value={race.seat_type}
                    onChange={(e) => updateRace(ri, "seat_type", e.target.value)}
                    className="input"
                  >
                    <option value="single">Single (radio)</option>
                    <option value="multi">Multi (checkbox)</option>
                  </select>
                </label>
                <label className="field">
                  <span className="field-label">Max Selections</span>
                  <input
                    type="number"
                    min={1}
                    value={race.max_selections}
                    onChange={(e) => updateRace(ri, "max_selections", parseInt(e.target.value) || 1)}
                    className="input"
                    disabled={race.seat_type === "single"}
                  />
                </label>
              </div>

              <div className="candidates-section">
                <div className="candidates-header">
                  <span className="field-label">Candidates ({race.candidates.length})</span>
                  <button className="btn btn-ghost btn-sm" onClick={() => addCandidate(ri)}>
                    + Add Candidate
                  </button>
                </div>
                {race.candidates.map((cand, ci) => (
                  <div key={ci} className="candidate-builder-row">
                    <input
                      type="text"
                      value={cand.candidate_id}
                      onChange={(e) => updateCandidate(ri, ci, "candidate_id", e.target.value)}
                      placeholder="cand-001"
                      className="input mono cand-id"
                    />
                    <input
                      type="text"
                      value={cand.name}
                      onChange={(e) => updateCandidate(ri, ci, "name", e.target.value)}
                      placeholder="Candidate Name"
                      className="input cand-name"
                    />
                    <input
                      type="text"
                      value={cand.party}
                      onChange={(e) => updateCandidate(ri, ci, "party", e.target.value)}
                      placeholder="Party"
                      className="input cand-party"
                    />
                    <button className="btn btn-danger btn-sm" onClick={() => removeCandidate(ri, ci)}>
                      X
                    </button>
                  </div>
                ))}
              </div>
            </div>
          ))}

          <div className="builder-actions">
            <button className="btn btn-ghost" onClick={addRace}>
              + Add Race
            </button>
            <button
              className="btn btn-primary btn-lg"
              onClick={submitElection}
              disabled={submitting || !electionId.trim()}
            >
              {submitting ? "Submitting..." : `Open Election${races.length > 0 ? ` (${races.length} races, ${races.reduce((s, r) => s + r.candidates.length, 0)} candidates)` : ""}`}
            </button>
          </div>

          {races.length > 0 && electionId && (
            <details className="json-preview">
              <summary>Submission JSON Preview</summary>
              <pre>{JSON.stringify({
                namespace: "civic.election",
                action: "OPEN_ELECTION",
                object_id: electionId,
                payload: { title: electionTitle, races },
              }, null, 2)}</pre>
            </details>
          )}
        </div>
      )}

      {view === "elections" && (
        <div className="elections-list">
          {elections.length === 0 && (
            <div className="empty-state">
              <p>No elections created yet.</p>
            </div>
          )}
          {elections.slice((page - 1) * PAGE_SIZE, page * PAGE_SIZE).map((e) => (
            <div key={e.election_id} className="card election-row">
              <div className="election-row-info">
                <h3>{e.title ?? e.election_id}</h3>
                <div className="election-row-meta">
                  <span className="mono">{e.election_id}</span>
                  <span className={`status-badge ${e.status === "open" ? "open" : "closed"}`}>{e.status}</span>
                  <span className="badge-info">{e.race_count} races</span>
                </div>
              </div>
              <div className="election-row-actions">
                {e.status === "open" && (
                  <button className="btn btn-danger btn-sm" onClick={() => closeElection(e.election_id)}>
                    Close Election
                  </button>
                )}
              </div>
            </div>
          ))}
          {elections.length > PAGE_SIZE && (
            <div style={{ display: "flex", justifyContent: "center", gap: 8, marginTop: 16 }}>
              <button className="btn btn-ghost btn-sm" disabled={page <= 1} onClick={() => setPage(page - 1)}>« Prev</button>
              <span className="meta-text">Page {page} of {Math.ceil(elections.length / PAGE_SIZE)}</span>
              <button className="btn btn-ghost btn-sm" disabled={page >= Math.ceil(elections.length / PAGE_SIZE)} onClick={() => setPage(page + 1)}>Next »</button>
            </div>
          )}
        </div>
      )}
      {view === "voters" && (
        <div className="builder">
          <div className="card">
            <h3>Register Voter</h3>
            <p className="muted" style={{ marginBottom: 16 }}>
              Attest a voter in person: DID, jurisdiction, and a reference to the
              person. No identity document is uploaded, and the person reference is
              what keeps a holder to one ballot no matter how many wallets they
              create. Jurisdiction path is slash-separated, e.g.{" "}
              <code className="mono">PH/NCR/Quezon City/District 1</code>
            </p>
            <div className="form-row">
              <label className="field">
                <span className="field-label">Voter DID</span>
                <input
                  type="text"
                  value={voterDid}
                  onChange={(e) => setVoterDid(e.target.value)}
                  placeholder="did:key:ed25519:..."
                  className="input mono"
                />
              </label>
            </div>
            <div className="form-row">
              <label className="field field-grow">
                <span className="field-label">Jurisdiction Path (slash-separated)</span>
                <input
                  type="text"
                  value={voterJurisdiction}
                  onChange={(e) => setVoterJurisdiction(e.target.value)}
                  placeholder="PH/NCR/Quezon City/District 1"
                  className="input"
                />
              </label>
            </div>
            <div className="form-row">
              <label className="field field-grow">
                <span className="field-label">Person reference (hashed ID seen in person)</span>
                <input
                  type="text"
                  value={voterPersonRef}
                  onChange={(e) => setVoterPersonRef(e.target.value)}
                  placeholder="sha256 of the identity document, salted by the registrar"
                  className="input mono"
                  title="The ledger refuses a second voter record or KYC approval that reuses this reference, so one person cannot enrol several wallets."
                />
              </label>
            </div>
            <div className="builder-actions">
              <button
                className="btn btn-primary btn-lg"
                onClick={registerVoter}
                disabled={registering || !voterDid.trim() || !voterJurisdiction.trim() || !voterPersonRef.trim()}
              >
                {registering ? "Attesting..." : "Attest Voter"}
              </button>
            </div>
          </div>

          <div className="card">
            <h4>Attested voters ({registeredVoters.length})</h4>
            {registeredVoters.length === 0 && (
              <p className="muted">No attested voters in civic.registry yet.</p>
            )}
            {registeredVoters.map((voter) => (
              <div key={voter.did} className="election-row-actions" style={{ justifyContent: "space-between", alignItems: "center", padding: "8px 0", borderBottom: "1px solid var(--border)" }}>
                <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
                  <code className="mono" style={{ fontSize: "0.75rem" }}>{voter.did}</code>
                  <span className="meta-text">
                    {(voter.jurisdiction_path || []).join(" / ") || "no jurisdiction"}
                    {voter.person_ref ? ` · person: ${voter.person_ref}` : " · no person reference"}
                  </span>
                </div>
                <button
                  className="btn btn-danger btn-sm"
                  onClick={() => revokeVoter(voter.did)}
                  disabled={revokingVoterDid === voter.did}
                >
                  {revokingVoterDid === voter.did ? "Revoking..." : "Revoke"}
                </button>
              </div>
            ))}
          </div>

          <PersonRefTool onUse={setVoterPersonRef} />

          <div className="card">
            <h4>Quick-fill locations</h4>
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap", marginTop: 8 }}>
              {[
                { label: "PH / NCR / Quezon City / D1", value: "PH/NCR/Quezon City/District 1" },
                { label: "PH / NCR / Manila / D2", value: "PH/NCR/Manila/District 2" },
                { label: "PH / NCR / Makati", value: "PH/NCR/Makati" },
                { label: "PH / IV-A / Cavite", value: "PH/Region IV-A/Cavite" },
              ].map((loc) => (
                <button
                  key={loc.value}
                  className="btn btn-ghost btn-sm"
                  onClick={() => setVoterJurisdiction(loc.value)}
                >
                  {loc.label}
                </button>
              ))}
            </div>
          </div>
        </div>
      )}

      {view === "kyc" && (
        <div className="elections-list">
          <PersonRefTool onUse={setKycPersonRefInput} />
          {kycSubmissions.length === 0 && (
            <div className="empty-state"><p>No KYC submissions yet.</p></div>
          )}
          {(() => {
            const filtered = kycSubmissions
              .filter((k) => k.status === "submitted" || k.status === "approved")
              .sort((a, b) => (a.status === "submitted" ? -1 : 1) - (b.status === "submitted" ? -1 : 1));
            if (filtered.length === 0 && kycSubmissions.length > 0) {
              return <div className="empty-state"><p>No pending or approved KYC submissions.</p></div>;
            }
            const paged = filtered.slice((page - 1) * PAGE_SIZE, page * PAGE_SIZE);
            return (
              <>
                {paged.map((k) => (
            <div key={k.did} className="card election-row">
              <div className="election-row-info">
                <h3>{(() => {
                  const dc = decryptedKyc[k.did];
                  if (dc) return dc.full_name;
                  if (k.encrypted?.ciphertext_hex) return "🔒 Encrypted";
                  return k.full_name ?? "Unknown";
                })()}</h3>
                <div className="election-row-meta">
                  <span className="mono" title={k.did}>{k.did.slice(0, 40)}...</span>
                  <span className={`status-badge ${k.status === "approved" ? "open" : k.status === "submitted" ? "open" : "closed"}`} style={k.status === "submitted" ? {background: "var(--accent-weak)", color: "var(--accent)"} : {}}>
                    {k.status}
                  </span>
                  {k.encrypted?.ciphertext_hex && !decryptedKyc[k.did] && (
                    <button
                      className="btn btn-ghost btn-sm"
                      onClick={() => handleDecryptKyc(k.did, k.encrypted)}
                      disabled={decryptingDid === k.did}
                      style={{ marginLeft: 4, fontSize: "0.72rem", padding: "2px 10px" }}
                    >
                      {decryptingDid === k.did ? "Decrypting…" : "Decrypt"}
                    </button>
                  )}
                </div>
                {(() => {
                  const dc = decryptedKyc[k.did];
                  if (dc) {
                    return (
                      <>
                        <div className="meta-text" style={{ marginTop: 4 }}>
                          Physical address: {dc.address}
                        </div>
                      </>
                    );
                  }
                  return null;
                })()}
                {k.jurisdiction_path && (
                  <div className="meta-text">
                    Jurisdiction: {k.jurisdiction_path.join(" / ")}
                  </div>
                )}
                {k.author && (
                  <div className="meta-text">
                    Voter DID: <span className="mono">{k.author.slice(0, 48)}...</span>
                  </div>
                )}
                {k.verified_by && (
                  <div className="meta-text">
                    Approved by: <span className="mono">{k.verified_by.slice(0, 40)}...</span>
                  </div>
                )}
              </div>
              <div className="election-row-actions">
                {k.status === "submitted" && (
                  <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                    <input
                      type="text"
                      value={approvingDid === k.did ? kycJurisdictionInput : ""}
                      onChange={(e) => setKycJurisdictionInput(e.target.value)}
                      onClick={() => { setApprovingDid(k.did); setKycJurisdictionInput(""); }}
                      placeholder="PH/NCR/City/District"
                      className="input"
                      style={{ width: 180, fontSize: "0.78rem" }}
                      disabled={!decryptedKyc[k.did]}
                    />
                    <input
                      type="text"
                      value={approvingDid === k.did ? kycPersonRefInput : ""}
                      onChange={(e) => setKycPersonRefInput(e.target.value)}
                      onClick={() => { setApprovingDid(k.did); setKycPersonRefInput(""); }}
                      placeholder="Person ref (hashed ID)"
                      className="input"
                      style={{ width: 190, fontSize: "0.78rem" }}
                      disabled={!decryptedKyc[k.did]}
                      title="Registrar-issued reference to the verified identity. The ledger refuses a second approval with the same reference, so one person cannot register several wallets."
                    />
                    <button
                      className="btn btn-primary btn-sm"
                      onClick={() => approveKyc(k.did, kycJurisdictionInput, kycPersonRefInput)}
                      disabled={(approvingDid === k.did && (!kycJurisdictionInput.trim() || !kycPersonRefInput.trim())) || !decryptedKyc[k.did]}
                      title={!decryptedKyc[k.did] ? "Decrypt the KYC payload first" : undefined}
                    >
                      {approvingDid === k.did ? "Confirm" : "Approve"}
                    </button>
                  </div>
                )}
                {k.status === "approved" && (
                  <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                    {k.person_ref ? (
                      <span className="meta-text" title="Registrar-issued reference to the verified identity">
                        person: <code>{k.person_ref}</code>
                      </span>
                    ) : (
                      <>
                        <input
                          type="text"
                          value={approvingDid === k.did ? kycPersonRefInput : ""}
                          onChange={(e) => setKycPersonRefInput(e.target.value)}
                          onClick={() => { setApprovingDid(k.did); setKycPersonRefInput(""); }}
                          placeholder="Person ref (hashed ID)"
                          className="input"
                          style={{ width: 190, fontSize: "0.78rem" }}
                          title="This identity was approved before person references were required. Adding one makes its ballots count once per person instead of once per wallet."
                        />
                        <button
                          className="btn btn-primary btn-sm"
                          onClick={() => approveKyc(k.did, (k.jurisdiction_path || []).join("/"), kycPersonRefInput)}
                          disabled={approvingDid === k.did && !kycPersonRefInput.trim()}
                        >
                          {approvingDid === k.did ? "Confirm" : "Link person"}
                        </button>
                      </>
                    )}
                    <button className="btn btn-danger btn-sm" onClick={() => revokeKyc(k.did)}>
                      Revoke
                    </button>
                  </div>
                )}
              </div>
            </div>
                ))}
                {filtered.length > PAGE_SIZE && (
                  <div style={{ display: "flex", justifyContent: "center", gap: 8, marginTop: 16 }}>
                    <button className="btn btn-ghost btn-sm" disabled={page <= 1} onClick={() => setPage(page - 1)}>« Prev</button>
                    <span className="meta-text">Page {page} of {Math.ceil(filtered.length / PAGE_SIZE)}</span>
                    <button className="btn btn-ghost btn-sm" disabled={page >= Math.ceil(filtered.length / PAGE_SIZE)} onClick={() => setPage(page + 1)}>Next »</button>
                  </div>
                )}
              </>
            );
          })()}
        </div>
      )}

      {view === "tally" && (
        <div className="builder">
          <div className="card">
            <h3>Decrypt &amp; Tally Ballots</h3>
            <p className="muted" style={{ marginBottom: 16 }}>
              Fetch post-quantum encrypted ballots from the chain and decrypt them
              locally using this browser's hybrid tally keyring (X25519 +
              ML-KEM-768). Only the admin who created the election can decrypt
              the ballots.
            </p>
            <div className="form-row">
              <label className="field field-grow">
                <span className="field-label">Election ID</span>
                <input
                  type="text"
                  value={tallyElectionId}
                  onChange={(e) => setTallyElectionId(e.target.value)}
                  placeholder="elec-2028-national"
                  className="input mono"
                />
              </label>
            </div>
            <div className="builder-actions">
              <button
                className="btn btn-primary btn-lg"
                onClick={decryptTally}
                disabled={tallying || !tallyElectionId.trim()}
              >
                {tallying ? "Decrypting..." : "Decrypt & Tally"}
              </button>
            </div>
          </div>

          {tallyResult && (
            <div className="card">
              <h3>Results — {tallyResult.election_id}</h3>
              <div className="election-row-meta" style={{ marginBottom: 16 }}>
                <span className="badge-info">{tallyResult.total_ballots} total ballots</span>
                <span className="badge-info">{tallyResult.decrypted} decrypted</span>
                {tallyResult.failed > 0 && (
                  <span className="status-badge closed">{tallyResult.failed} failed</span>
                )}
              </div>
              {Object.entries(tallyResult.tally).map(([raceId, candidates]) => (
                <div key={raceId} className="race-tally" style={{ marginBottom: 20 }}>
                  <h4 style={{ textTransform: "capitalize" }}>{raceId}</h4>
                  <div className="tally-bars">
                    {Object.entries(candidates as Record<string, number>)
                      .sort(([, a], [, b]) => (b as number) - (a as number))
                      .map(([cid, count]) => {
                        const max = Math.max(...Object.values(candidates as Record<string, number>), 1);
                        return (
                          <div key={cid} className="tally-row" style={{
                            display: "flex", alignItems: "center", gap: 8, marginBottom: 4,
                          }}>
                            <span className="tally-label" style={{ width: 150 }}>{cid}</span>
                            <div style={{
                              flex: 1, height: 24, background: "var(--bg)", borderRadius: 4,
                              overflow: "hidden",
                            }}>
                              <div style={{
                                width: `${((count as number) / max) * 100}%`,
                                height: "100%",
                                background: "var(--accent)",
                                borderRadius: 4,
                                display: "flex",
                                alignItems: "center",
                                paddingLeft: 8,
                                color: "white",
                                fontSize: "0.8rem",
                              }}>
                                {count as number}
                              </div>
                            </div>
                          </div>
                        );
                      })}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {view === "admins" && (
        <div className="builder">
          <div className="card">
            <h3>Admin Management — Smart Contract</h3>
            <p className="muted" style={{ marginBottom: 16 }}>
              Admin assignments are powered by the <code>admin-registry</code> WASM smart contract.
              All operations require a wallet signature verified on-chain by the contract.
            </p>
            <div style={{ marginBottom: 20 }}>
              <h4 style={{ marginBottom: 8 }}>Your post-quantum key</h4>
              {walletHybridKey ? (
                <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                  <code className="mono" style={{ fontSize: "0.68rem", wordBreak: "break-all" }}>
                    {walletHybridKey}
                  </code>
                  <button
                    className="btn btn-ghost btn-sm"
                    onClick={() => void navigator.clipboard.writeText(walletHybridKey)}
                  >
                    Copy
                  </button>
                  <span className="meta-text">
                    Paste this into the target key below and assign yourself to enrol it.
                  </span>
                </div>
              ) : (
                <p className="muted" style={{ margin: 0 }}>
                  The connected wallet did not publish a hybrid key, so admin actions
                  are signed classically. Connect a wallet that supports post-quantum
                  login to enrol one.
                </p>
              )}
            </div>

            <div style={{ marginBottom: 24 }}>
              <h4 style={{ marginBottom: 12 }}>Assign New Admin</h4>
              <div className="form-row">
                <label className="field field-grow">
                  <span className="field-label">Admin DID</span>
                  <input
                    type="text"
                    value={newAdminDid}
                    onChange={(e) => setNewAdminDid(e.target.value)}
                    placeholder="did:key:ed25519:..."
                    className="input mono"
                  />
                </label>
              </div>
              <div className="form-row">
                <label className="field">
                  <span className="field-label">Role</span>
                  <select
                    value={newAdminRole}
                    onChange={(e) => setNewAdminRole(e.target.value)}
                    className="input"
                  >
                    <option value="election-commissioner">Election Commissioner</option>
                    <option value="governance-body">Governance Body</option>
                    <option value="admin">Admin</option>
                  </select>
                </label>
                <label className="field">
                  <span className="field-label">Scope</span>
                  <select
                    value={newAdminScope}
                    onChange={(e) => setNewAdminScope(e.target.value)}
                    className="input"
                  >
                    <option value="national">National</option>
                    <option value="regional">Regional</option>
                    <option value="local">Local</option>
                  </select>
                </label>
              </div>
              <div className="form-row">
                <label className="field field-grow">
                  <span className="field-label">
                    Target hybrid public key (optional, Ed25519 then ML-DSA-65 hex)
                  </span>
                  <input
                    type="text"
                    value={newAdminHybridKey}
                    onChange={(e) => setNewAdminHybridKey(e.target.value)}
                    placeholder="3968 hex characters"
                    className="input mono"
                    title="When set, every later admin action from that DID must carry a hybrid signature."
                  />
                </label>
              </div>
              <div className="builder-actions">
                <button
                  className="btn btn-primary btn-lg"
                  onClick={assignAdmin}
                  disabled={adminActionPending || !newAdminDid.trim()}
                >
                  {adminActionPending ? "Signing..." : "Assign Admin (Sign)"}
                </button>
              </div>
            </div>
          </div>

          <div className="card">
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 12 }}>
              <h4>Active Admins</h4>
              <button className="btn btn-sm btn-ghost" onClick={fetchAdmins}>Refresh</button>
            </div>
            {adminList.length === 0 ? (
              <p className="muted">No admins loaded. Click Refresh or deploy the admin-registry contract first.</p>
            ) : (
              <table style={{ width: "100%", borderCollapse: "collapse" }}>
                <thead>
                  <tr style={{ textAlign: "left", borderBottom: "1px solid var(--border)" }}>
                    <th style={{ padding: "8px" }}>DID</th>
                    <th style={{ padding: "8px" }}>Role</th>
                    <th style={{ padding: "8px" }}>Scope</th>
                    <th style={{ padding: "8px" }}></th>
                  </tr>
                </thead>
                <tbody>
                  {adminList.map((admin) => (
                    <tr key={admin.did} style={{ borderBottom: "1px solid var(--border)" }}>
                      <td style={{ padding: "8px" }} className="mono" title={admin.did}>
                        {admin.did.length > 40 ? `${admin.did.slice(0, 20)}...${admin.did.slice(-12)}` : admin.did}
                      </td>
                      <td style={{ padding: "8px" }}>{admin.role}</td>
                      <td style={{ padding: "8px" }}>{admin.scope}</td>
                      <td style={{ padding: "8px" }}>
                        {admin.did !== walletDid && (
                          <button
                            className="btn btn-sm"
                            style={{ color: "var(--danger)" }}
                            onClick={() => revokeAdmin(admin.did)}
                            disabled={adminActionPending}
                          >
                            Revoke
                          </button>
                        )}
                        {admin.did === walletDid && (
                          <span className="muted" style={{ fontSize: "0.8rem" }}>(you)</span>
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
// Registrar helper: derive the person reference from the identity document the
// registrar saw in person. Same inputs must always produce the same reference,
// because it is what links a holder's wallets to a single ballot.
function PersonRefTool({ onUse }: { onUse: (value: string) => void }) {
  const [documentType, setDocumentType] = useState("passport");
  const [documentNumber, setDocumentNumber] = useState("");
  const [jurisdiction, setJurisdiction] = useState("");
  const [salt, setSalt] = useState(() => localStorage.getItem("citizen.registrar.salt") ?? "");
  const [derived, setDerived] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const rememberSalt = (value: string) => {
    setSalt(value);
    localStorage.setItem("citizen.registrar.salt", value);
  };

  const derive = async () => {
    setError(null);
    const parts = [
      documentType.trim(),
      documentNumber.trim().toUpperCase(),
      jurisdiction.split("/").map((level) => level.trim()).filter(Boolean).join("/"),
      salt.trim(),
    ];
    if (!parts[1] || !parts[2] || !parts[3]) {
      setError("Document number, jurisdiction, and registrar salt are all required.");
      return;
    }
    const basis = parts.join("|");
    const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(basis));
    const hex = Array.from(new Uint8Array(digest))
      .map((byte) => byte.toString(16).padStart(2, "0"))
      .join("");
    setDerived(hex.slice(0, 32));
  };

  return (
    <div className="card">
      <h4>Derive person reference</h4>
      <p className="muted" style={{ marginBottom: 12 }}>
        sha256(<code className="mono">type|number|jurisdiction|salt</code>) truncated to
        32 hex characters. Use the same salt for this registrar and the same inputs
        for the KYC tab, otherwise one person can end up with two references.
      </p>
      <div className="form-row">
        <label className="field">
          <span className="field-label">Document type</span>
          <input
            className="input"
            value={documentType}
            onChange={(e) => setDocumentType(e.target.value)}
            placeholder="passport"
          />
        </label>
        <label className="field field-grow">
          <span className="field-label">Document number</span>
          <input
            className="input mono"
            value={documentNumber}
            onChange={(e) => setDocumentNumber(e.target.value)}
            placeholder="P1234567"
          />
        </label>
      </div>
      <div className="form-row">
        <label className="field field-grow">
          <span className="field-label">Jurisdiction path</span>
          <input
            className="input"
            value={jurisdiction}
            onChange={(e) => setJurisdiction(e.target.value)}
            placeholder="PH/NCR/Quezon City/District 1"
          />
        </label>
        <label className="field field-grow">
          <span className="field-label">Registrar salt (kept on this device)</span>
          <input
            className="input mono"
            value={salt}
            onChange={(e) => rememberSalt(e.target.value)}
            placeholder="office-specific secret"
          />
        </label>
      </div>
      {error && <div className="banner banner-error" style={{ marginBottom: 8 }}>{error}</div>}
      <div className="builder-actions">
        <button className="btn btn-ghost" onClick={derive} disabled={!documentNumber.trim() || !jurisdiction.trim() || !salt.trim()}>
          Compute
        </button>
        {derived && (
          <>
            <code className="mono" style={{ alignSelf: "center" }}>{derived}</code>
            <button className="btn btn-primary btn-sm" onClick={() => onUse(derived)}>
              Use this reference
            </button>
          </>
        )}
      </div>
    </div>
  );
}
