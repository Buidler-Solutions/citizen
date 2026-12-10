# Civic Voting Operator Runbook

This runbook covers the end-to-end operation of Citizen Protocol's civic voting system — from genesis bootstrap and election creation to ballot submission, tally verification, and post-election audit. It covers both the **proposal model** (simple yes/no/abstain) and the **election model** (multi-position ballots with custom candidates).

## One vote per verified person, not per wallet

Voting rights are bound to the **verified person**, not to a wallet address. A
wallet is disposable: a voter or token holder can create any number of wallets,
so counting ballots per wallet would let the same person vote repeatedly.

The anchor is the `person_ref` on the `APPROVE_KYC` entry. The civic
administrator issues it during identity verification as a hash of the verified
identity document (for example `sha256(document_type | document_number |
jurisdiction | registrar_salt)`). The ledger enforces the property twice:

1. **At approval time.** `kyc_verification_policy` rejects an `APPROVE_KYC` whose
   `person_ref` already belongs to another identity, so one verified person
   cannot hold several approved Citizen identities in the first place.
2. **At ballot time.** `civic_voting_policy` and `election_ballot_policy` resolve
   the author's `person_ref` from `identity.kyc` and reject a ballot when any
   other wallet with the same person reference already voted on the same
   proposal or election. This also covers approvals that predate the person
   reference.

The wallet-level guard stays as a first line of defense (a single wallet cannot
vote twice), but the person-level guard is the authoritative rule. Operators can
also set `require_registration = true` on `civic_voting_policy` so wallets with
no approved identity cannot vote at all.

```
person_ref  = hash(verified identity)      issued once per person by the registrar
wallet A    ─┐
wallet B    ─┼─ same person_ref ──> first CAST_BALLOT accepted, the rest rejected
wallet C    ─┘
```

Because the person reference appears on-chain, wallets of the same person are
linkable by design; that linkage is the price of person-level uniqueness without
zero-knowledge nullifiers. Registrar salts limit cross-jurisdiction correlation.

### Issuing the person reference

The ledger never derives the reference; the registrar does, from what they saw
in person, and enters it during approval or attestation. The canonical formula
is:

```
person_ref = sha256(document_type | document_number | jurisdiction_path | registrar_salt)[0:32]
```

`document_number` is upper-cased, `jurisdiction_path` uses the same slash form
as the enrolment (`PH/NCR/Quezon City/District 1`), and the salt belongs to the
registrar office. No secrets are published: only the truncated digest reaches
the chain, and the salt stays with the registrar.

Two ways to produce it:

- **Console.** The Voters and KYC tabs have a **Derive person reference** card.
  Enter the document type, number, jurisdiction, and salt; it shows the digest
  and fills the field with one click. The salt is remembered in that browser.
- **Command line.**

  ```sh
  printf '%s' 'passport|P1234567|PH/NCR/Quezon City/District 1|registrar-salt-1' \
    | shasum -a 256 | cut -c1-32
  ```

Rules that keep the reference meaningful:

- Use the same salt for a given registrar office forever. Change it and the same
  person gets a second reference, which is exactly the duplicate the ledger is
  trying to prevent.
- Use the same inputs for document KYC and attested enrolment of one person, so
  both paths produce one reference.
- No document at hand is fine: pass the registrar's own stable identifier for
  the person (roster number, household id) as `document_number`. The property
  that matters is that the office never issues two references for one person.

## Attested enrolment (no identity document)

Document KYC is not the only way into the electorate. A registrar who has seen
the person in the field can attest them in `civic.registry`, and that record is
enough for `require_registration` and for jurisdiction matching. Nothing about
the person's documents is submitted, encrypted, or stored.

| Action | Author | Payload | Effect |
|--------|--------|---------|--------|
| `REGISTER_VOTER` | civic admin | `voter_did`, `jurisdiction_path`, `person_ref` | Enrols the wallet as a voter |
| `UPDATE_JURISDICTION` | civic admin | `voter_did`, `new_jurisdiction_path` | Moves an existing voter |
| `REVOKE_VOTER` | civic admin | `voter_did` | Withdraws the enrolment, ballots stop counting |

Rules the ledger enforces:

- Only an authorised admin may post any of the three actions
  (`voter_registration_policy` calls the same admin gate as election creation).
- `REGISTER_VOTER` requires at least one jurisdiction level, and `person_ref`
  when `require_person_ref = true` is set on the registry policy.
- One person, one record: a `person_ref` already used by another registration or
  by an `APPROVE_KYC` identity is rejected.
- A voter is registered once; later changes go through `UPDATE_JURISDICTION`.
- Attested jurisdiction wins over a KYC jurisdiction when a wallet holds both,
  because the registrar recorded it for election purposes.

```toml
[[namespaces.validators]]
name = "allowed_actions"
config.actions = ["REGISTER_VOTER", "UPDATE_JURISDICTION", "REVOKE_VOTER"]

[[namespaces.validators]]
name = "voter_registration_policy"
config.admin_namespace = "civic.admin"
config.kyc_namespace = "identity.kyc"
config.require_person_ref = true

[[namespaces.validators]]
name = "voter_jurisdiction_policy"
config.election_namespace = "civic.election"
config.registry_namespace = "civic.registry"
config.kyc_namespace = "identity.kyc"
```

Enrolment data is public on-chain: the DID, the jurisdiction path, the person
reference, and which registrar attested it. No name, address, or document
number is involved, so this path can be used where collecting documents is
disproportionate or not legally possible.

Operators can read the registry with `GET /api/v1/civic/registry` and
`GET /api/v1/civic/registry/:did`; the console's Voters tab attests and revokes
from the same records.


## Architecture Overview

```
┌─────────────────────────────────────────────────────────────┐
│                     civic.election                          │
│  OPEN_ELECTION { races: [president, senator, congress],     │
│    tally_x25519_public_key, tally_mlkem_public_key,        │
│    tally_kem_algorithm, tally_reader_id }                  │
│  CLOSE_ELECTION                                             │
└───────────────┬─────────────────────────────────────────────┘
                │ referenced by
┌───────────────▼─────────────────────────────────────────────┐
│                 civic.election.ballot                       │
│  CAST_BALLOT { election_id, race_ids,                       │
│    enc_ballot, epk, wrapped_dek, wrap_context,             │
│    reader_id, wrap_version: 2, kem_algorithm }             │
│  (selections sealed under the hybrid X25519 + ML-KEM-768   │
│   tally wrap; plaintext selections also accepted)          │
│  Validated by: election_ballot_policy                       │
└─────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────┐
│                     civic.proposal                          │
│  OPEN_PROPOSAL { title, description }                       │
│  CLOSE_PROPOSAL                                             │
└───────────────┬─────────────────────────────────────────────┘
                │ referenced by
┌───────────────▼─────────────────────────────────────────────┐
│                      civic.ballot                           │
│  CAST_BALLOT { proposal_id, choice: "yes"|"no"|"abstain" }  │
│  Validated by: civic_voting_policy                          │
└─────────────────────────────────────────────────────────────┘
```

Four namespaces total. Two voting models, both enforced at the protocol level.

## Pre-flight: Namespace Bootstrap

The voting namespaces must be bootstrapped at genesis or via governance action before any ballots can be cast. The default genesis config includes all four:

```rust
// civic.proposal — simple proposal lifecycle
NamespaceRuleset {
    namespace: "civic.proposal",
    validators: [allowed_actions { actions: ["OPEN_PROPOSAL", "CLOSE_PROPOSAL"] }],
},

// civic.ballot — simple yes/no/abstain ballots
NamespaceRuleset {
    namespace: "civic.ballot",
    validators: [civic_voting_policy {
        proposal_namespace: "civic.proposal",
        valid_choices: ["yes", "no", "abstain"]
    }],
},

// civic.election — multi-position election lifecycle
NamespaceRuleset {
    namespace: "civic.election",
    validators: [allowed_actions { actions: ["OPEN_ELECTION", "CLOSE_ELECTION"] }],
},

// civic.election.ballot — multi-race ballots with candidate selection
NamespaceRuleset {
    namespace: "civic.election.ballot",
    validators: [election_ballot_policy {
        election_namespace: "civic.election"
    }],
},
```

### Verification

```bash
# After node startup, confirm all four namespaces exist:
curl -s http://127.0.0.1:8081/namespaces | jq '.namespaces[] | select(.namespace | startswith("civic")) | {namespace, rules_hash}'
```

Expected output should list `civic.proposal`, `civic.ballot`, `civic.election`, and `civic.election.ballot`.

---

## Model A: Proposal Voting (Simple Yes/No/Abstain)

Use this for referendums, budget approvals, policy questions, and single-proposition votes.

### 1. Open a Proposal

A governance body opens a proposal:

```bash
curl -s -X POST http://127.0.0.1:8081/api/v1/entries/submit \
  -H "Content-Type: application/json" \
  -d '{
    "entry_id": "'$(uuidgen)'",
    "namespace": "civic.proposal",
    "action": "OPEN_PROPOSAL",
    "object_id": "prop-budget-2026",
    "payload": {
      "title": "Fiscal Year 2026 National Budget",
      "description": "Approve the proposed national budget allocation for fiscal year 2026"
    },
    "author": "governance:vote",
    "signature": "placeholder",
    "timestamp": '$(date +%s)',
    "privacy_flag": false,
    "privacy_mode": "none"
  }' | jq .
```

### 2. Citizens Cast Ballots

Each citizen submits one `CAST_BALLOT` entry to `civic.ballot`:

```bash
curl -s -X POST http://127.0.0.1:8081/api/v1/entries/submit \
  -H "Content-Type: application/json" \
  -d '{
    "entry_id": "'$(uuidgen)'",
    "namespace": "civic.ballot",
    "action": "CAST_BALLOT",
    "object_id": "ballot-alice-prop-budget-2026",
    "payload": {
      "proposal_id": "prop-budget-2026",
      "choice": "yes"
    },
    "author": "did:citizen:alice",
    "signature": "placeholder",
    "timestamp": '$(date +%s)',
    "privacy_flag": false,
    "privacy_mode": "none"
  }' | jq .
```

### 3. Read Live Tally

```bash
curl -s http://127.0.0.1:8081/api/v1/civic/proposals/prop-budget-2026/tally | jq .
```

```json
{
  "proposal_id": "prop-budget-2026",
  "total_ballots": 327,
  "tally": { "abstain": 12, "no": 115, "yes": 200 },
  "voters": ["did:citizen:alice", "did:citizen:bob", "..."]
}
```

### 4. Close the Proposal

```bash
curl -s -X POST http://127.0.0.1:8081/api/v1/entries/submit \
  -H "Content-Type: application/json" \
  -d '{
    "entry_id": "'$(uuidgen)'",
    "namespace": "civic.proposal",
    "action": "CLOSE_PROPOSAL",
    "object_id": "prop-budget-2026",
    "payload": {},
    "author": "governance:vote",
    "signature": "placeholder",
    "timestamp": '$(date +%s)',
    "privacy_flag": false,
    "privacy_mode": "none"
  }' | jq .
```

After closure, any further ballots for this proposal will be rejected by `civic_voting_policy` with a "been closed" error.

### Validation Rules (civic_voting_policy)

| Check | Error message |
|-------|---------------|
| Action must be `CAST_BALLOT` | `unsupported action` |
| `payload.proposal_id` required | `proposal_id is required` |
| `payload.choice` required | `choice is required` |
| Choice in `valid_choices` | `not in valid choices` |
| Proposal exists and is open | `not open or does not exist` |
| Proposal not closed | `been closed` |
| No prior ballot from same author | `already cast a ballot` |
| No prior ballot from another wallet of the same verified person | `one vote per verified person` |
| Author has an approved identity when `require_registration = true` | `only verified voters may vote` |

### Configuring person-level voting

`civic_voting_policy` and `election_ballot_policy` accept two optional keys:

| Key | Default | Effect |
|-----|---------|--------|
| `kyc_namespace` | `identity.kyc` | Namespace the policy reads `APPROVE_KYC`/`REVOKE_KYC` entries from |
| `require_registration` | `false` | Rejects ballots from wallets with no approved identity |

Leave `require_registration = false` for public consultations where any wallet
may cast one ballot. Set it to `true` for government elections: without it an
unverified person can hold many wallets and vote once from each, because only
wallets with a person reference are linked together.

```toml
[[namespaces.validators]]
name = "civic_voting_policy"
config.proposal_namespace = "civic.proposal"
config.valid_choices = ["yes", "no", "abstain"]
config.kyc_namespace = "identity.kyc"
config.require_registration = true

[[namespaces.validators]]
name = "kyc_verification_policy"
config.admin_namespace = "civic.admin"
config.require_person_ref = true
```

The triolet validator configs (`config/triolet/`, `config/join-kit/`) ship with
both flags enabled because that deployment runs the KYC-backed mobile wallet.
Localnet and solo configs leave `require_registration = false` so harnesses that
cast ballots from throwaway wallets keep working.

`kyc_verification_policy` accepts `require_person_ref` (default `false`). When
true, an `APPROVE_KYC` without `payload.person_ref` is rejected, so the console
cannot approve an identity that the ballot policies would be unable to link.

### Upgrading a network that already approved identities

Identities approved before person references existed have no reference, so
`require_registration = true` would shut them out. The ledger allows one
backfill: a second `APPROVE_KYC` for the same DID is accepted when the identity
has no reference yet and the new entry supplies one. The approval stays a
single approval, the audit trail keeps both entries, and the voter never loses
eligibility in between. Once the reference is recorded, any further approval is
rejected as before.

In the admin console, approved KYC rows show `person: ...` when the identity is
linked, and offer **Link person** when it is not. Order of operations for an
upgrade:

1. Publish the console build that collects person references.
2. Link every already-approved identity that should keep voting.
3. Set `require_person_ref = true` and `require_registration = true`.

Skipping step 2 is safe but shrinks the electorate to identities holding a
reference, which is why the order matters.

---

## Model B: Election Voting (Multi-Position with Candidates)

Use this for national elections, party primaries, local government races — any ballot where voters select candidates across multiple positions.

### 1. Design the Election Schema

Before submitting, design each race. A Philippine-style national election example:

```json
{
  "title": "2028 National and Local Elections",
  "races": [
    {
      "race_id": "president",
      "title": "President",
      "seat_type": "single",
      "max_selections": 1,
      "candidates": [
        { "candidate_id": "pres-alyssa-ong", "name": "Alyssa Ong", "party": "Partido ng Pagbabago" },
        { "candidate_id": "pres-bong-revilla", "name": "Bong Revilla Jr.", "party": "Lakas-CMD" },
        { "candidate_id": "pres-leni-robredo", "name": "Leni Robredo", "party": "Liberal Party" }
      ]
    },
    {
      "race_id": "senator",
      "title": "Senator (Top 12)",
      "seat_type": "multi",
      "max_selections": 12,
      "candidates": [
        { "candidate_id": "sen-mark-villar", "name": "Mark Villar", "party": "Nacionalista" },
        { "candidate_id": "sen-risa-hontiveros", "name": "Risa Hontiveros", "party": "Akbayan" },
        { "candidate_id": "sen-kiko-pangilinan", "name": "Kiko Pangilinan", "party": "Liberal" }
      ]
    },
    {
      "race_id": "congress-qc-d1",
      "title": "Congressman, Quezon City District 1",
      "seat_type": "single",
      "max_selections": 1,
      "candidates": [
        { "candidate_id": "qc1-juan-cruz", "name": "Juan Dela Cruz", "party": "Independent" },
        { "candidate_id": "qc1-maria-santos", "name": "Maria Santos", "party": "PPP" }
      ]
    },
    {
      "race_id": "mayor-manila",
      "title": "Mayor, City of Manila",
      "seat_type": "single",
      "max_selections": 1,
      "candidates": [
        { "candidate_id": "mnl-isko-moreno", "name": "Isko Moreno", "party": "Aksyon" },
        { "candidate_id": "mnl-honey-lacuna", "name": "Honey Lacuna", "party": "Asenso" }
      ]
    }
  ]
}
```

**Race field reference:**

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `race_id` | string | Yes | Unique within the election |
| `title` | string | Yes | Display name shown to voters |
| `seat_type` | `"single"` or `"multi"` | Yes | Determines radio vs checkbox UI |
| `max_selections` | number | Yes | Max candidates a voter can pick (1 for president, 12 for senators) |
| `candidates[]` | array | Yes | List of `{ candidate_id, name, party }` objects |

### 2. Open an Election

```bash
curl -s -X POST http://127.0.0.1:8081/api/v1/entries/submit \
  -H "Content-Type: application/json" \
  -d '{
    "entry_id": "'$(uuidgen)'",
    "namespace": "civic.election",
    "action": "OPEN_ELECTION",
    "object_id": "elec-2028-ph",
    "payload": {
      "title": "2028 National and Local Elections",
      "races": [...]  /* the full races array from above */
    },
    "author": "governance:vote",
    "signature": "placeholder",
    "timestamp": '$(date +%s)',
    "privacy_flag": false,
    "privacy_mode": "none"
  }' | jq .
```

### 3. Verify the Election is Listed

```bash
curl -s http://127.0.0.1:8081/api/v1/civic/elections | jq .
```

```json
{
  "elections": [
    {
      "election_id": "elec-2028-ph",
      "title": "2028 National and Local Elections",
      "opened_at": 1756675200,
      "opened_by": "governance:vote",
      "status": "open",
      "race_count": 4
    }
  ]
}
```

### 4. Citizens Cast Ballots

Each voter submits ONE entry to `civic.election.ballot` containing all their race selections:

```bash
curl -s -X POST http://127.0.0.1:8081/api/v1/entries/submit \
  -H "Content-Type: application/json" \
  -d '{
    "entry_id": "'$(uuidgen)'",
    "namespace": "civic.election.ballot",
    "action": "CAST_BALLOT",
    "object_id": "ballot-alice-elec-2028-ph",
    "payload": {
      "election_id": "elec-2028-ph",
      "selections": [
        { "race_id": "president", "candidate_ids": ["pres-leni-robredo"] },
        { "race_id": "senator", "candidate_ids": ["sen-risa-hontiveros", "sen-kiko-pangilinan"] },
        { "race_id": "congress-qc-d1", "candidate_ids": ["qc1-maria-santos"] },
        { "race_id": "mayor-manila", "candidate_ids": ["mnl-isko-moreno"] }
      ]
    },
    "author": "did:citizen:alice",
    "signature": "placeholder",
    "timestamp": '$(date +%s)',
    "privacy_flag": false,
    "privacy_mode": "none"
  }' | jq .
```

**Key behaviors:**
- Selections not made (missing races) are permitted — the voter abstains on those races
- All selections in the ballot are validated atomically: either the whole ballot is accepted or rejected
- A voter cannot submit a second ballot for the same election, and a second wallet held by the same verified person is rejected too (double-vote protection is per person, not per wallet)
- Voters can select fewer candidates than `max_selections` (up-to-N, not exactly-N)

### 5. Read Live Election Tally

```bash
curl -s http://127.0.0.1:8081/api/v1/civic/elections/elec-2028-ph/tally | jq .
```

```json
{
  "election_id": "elec-2028-ph",
  "total_ballots": 24501,
  "races": [
    {
      "race_id": "president",
      "title": "President",
      "seat_type": "single",
      "max_selections": 1,
      "tally": {
        "pres-alyssa-ong": 8234,
        "pres-bong-revilla": 5612,
        "pres-leni-robredo": 10655
      },
      "total_ballots": 24501
    },
    {
      "race_id": "senator",
      "title": "Senator (Top 12)",
      "seat_type": "multi",
      "max_selections": 12,
      "tally": {
        "sen-mark-villar": 18200,
        "sen-risa-hontiveros": 21045,
        "sen-kiko-pangilinan": 19321
      },
      "total_ballots": 24501
    }
  ],
  "voters": ["did:citizen:alice", "did:citizen:bob", "..."]
}
```

The tally aggregates per-candidate counts across all ballots for each race independently. For `multi` seat races, multiple voters select different subsets — each candidate selection increments that candidate's count by 1.

### 6. Close the Election

```bash
curl -s -X POST http://127.0.0.1:8081/api/v1/entries/submit \
  -H "Content-Type: application/json" \
  -d '{
    "entry_id": "'$(uuidgen)'",
    "namespace": "civic.election",
    "action": "CLOSE_ELECTION",
    "object_id": "elec-2028-ph",
    "payload": {},
    "author": "governance:vote",
    "signature": "placeholder",
    "timestamp": '$(date +%s)',
    "privacy_flag": false,
    "privacy_mode": "none"
  }' | jq .
```

### Validation Rules (election_ballot_policy)

| Check | Error message |
|-------|---------------|
| Action must be `CAST_BALLOT` | `unsupported action` |
| `payload.election_id` required | `election_id is required` |
| `payload.selections` array required | `selections array is required` |
| Each selection has `race_id` | `each selection requires a race_id` |
| `race_id` exists in election | `not found in election` |
| All `candidate_id`s are in race's candidate list | `not valid for race` |
| Selections ≤ `max_selections` | `allows N selections but M were given` |
| No duplicate candidate in same race | `duplicate candidate` |
| Election exists and is open | `not open or does not exist` |
| Election not closed | `been closed` |
| No prior ballot from same author for same election | `already cast a ballot` |

---

## Citizenship Gating

Both voting models can be gated behind CTZN citizenship token verification by adding `ctzn_citizenship_policy` to the ballot namespace rules:

```json
[
  {
    "name": "ctzn_citizenship_policy",
    "config": {
      "ctzn_module_id": "ctzn-token.v1",
      "required_schema": "citizenship",
      "required_tier": 2
    }
  },
  {
    "name": "election_ballot_policy",
    "config": { "election_namespace": "civic.election" }
  }
]
```

Tier levels for reference:

| Tier | Label | Typical use |
|------|-------|-------------|
| 0 | Registered | Basic registration, no voting rights |
| 1 | Silver | Local elections only |
| 2 | Gold | Full voting rights (national + local) |
| 3 | Platinum | Governance proposal authority |

When gated, ballots from non-citizens or expired/revoked tokens are rejected with a citizenship validation error before the election ballot policy even runs.

---

## Full API Reference

### Proposals

| Method | Path | Description |
|--------|------|-------------|
| GET | `/api/v1/civic/proposals` | List all proposals with status |
| GET | `/api/v1/civic/proposals/:id` | Get proposal detail |
| GET | `/api/v1/civic/proposals/:id/tally` | Get live tally |

### Elections

| Method | Path | Description |
|--------|------|-------------|
| GET | `/api/v1/civic/elections` | List all elections with race counts |
| GET | `/api/v1/civic/elections/:id` | Get election with all races and candidates |
| GET | `/api/v1/civic/elections/:id/tally` | Get per-race candidate tallies |

### Ballot Submission (both models)

| Method | Path | Description |
|--------|------|-------------|
| POST | `/api/v1/entries/submit` | Submit a ballot entry to the appropriate namespace |

Note: Ballots are submitted through the standard ledger entry pipeline, not a voting-specific endpoint. The namespace determines which policy validates the entry.

---

## Auditing & Verification

### Verify a Ballot Exists

```bash
# List all ballots for an election
curl -s http://127.0.0.1:8081/entries/civic.election.ballot | jq '.entries | map(select(.payload.election_id == "elec-2028-ph")) | length'
```

### Verify No Double Voting

```bash
# Check unique authors for a given election
curl -s http://127.0.0.1:8081/entries/civic.election.ballot | \
  jq '[.entries[] | select(.payload.election_id == "elec-2028-ph")] | group_by(.author) | map({author: .[0].author, count: length}) | map(select(.count > 1))'
```

Expected: empty array `[]`. Any non-empty result indicates a policy validation breach.

### Recompute Tally Independently

```bash
# Independent tally for president race
curl -s http://127.0.0.1:8081/entries/civic.election.ballot | \
  jq '[.entries[] | select(.payload.election_id == "elec-2028-ph") | .payload.selections[] | select(.race_id == "president") | .candidate_ids[]] | group_by(.) | map({candidate: .[0], votes: length})'
```

Compare against the API tally endpoint. They must match exactly.

### Full Vote Audit Trail

```bash
# Dump all ballots for an election with timestamps
curl -s http://127.0.0.1:8081/entries/civic.election.ballot | \
  jq '[.entries[] | select(.payload.election_id == "elec-2028-ph") | {author, timestamp, selections: .payload.selections}]' > election-audit.json
```

---

## Client Surfaces

### Web App (Vite + React)

```bash
cd civic-voting/
npm install
npm run dev      # starts on http://localhost:5174
npm run build    # production build to dist/
```

Dev server proxies `/api` to `http://127.0.0.1:8081`. For custom node URLs, set `VITE_NODE_URL=http://your-node:port` in `.env`.

### Mobile Wallet (Flutter)

The mobile wallet includes a Vote tab that browses elections, displays races with candidate selection, and submits signed ballots. Uses the wallet's Ed25519 key for ballot signing. See `wallet/mobile/lib/presentation/screens/vote_screen.dart`.

---

## Troubleshooting

### Ballot rejected: "proposal is not open or does not exist"

- Verify the `OPEN_PROPOSAL` or `OPEN_ELECTION` entry was accepted (HTTP 2xx)
- Check exact `proposal_id`/`election_id` matches `object_id` in the open entry
- Confirm the entry was submitted to the correct namespace (`civic.proposal` vs `civic.election`)

### Ballot rejected: "author has already cast a ballot"

Each verified person can cast one ballot per proposal or election, regardless of how many wallets they hold. To allow revoting, you must submit a governance proposal to change the policy (not recommended; double-voting prevention is a security property).

### Ballot rejected: "not valid for race"

- Verify the `candidate_id` exists in the election's race definition
- Check for typos in `candidate_id` values
- The candidate must exist in the `OPEN_ELECTION` payload at the time the ballot is submitted

### Ballot rejected: "allows N selections but M were given"

The ballot has more selections for a race than its `max_selections` allows. For a single-seat race like President, `max_selections` is 1 — selecting two candidates is rejected.

### Tally returns 404

The election or proposal ID may not have an `OPEN_*` entry in its namespace. Verify with:

```bash
curl -s http://127.0.0.1:8081/entries/civic.election | \
  jq '.entries | map(select(.action == "OPEN_ELECTION")) | .[].object_id'
```

### Namespace not found

If the voting namespaces aren't listed, they weren't bootstrapped at genesis. Check the node's genesis config for the four civic namespace rulesets. Nodes started without them will need a governance proposal to add them.

---

## Operational Checklist

### Pre-Election

- [ ] All four civic namespaces bootstrapped in genesis
- [ ] Election schema designed (races, candidates, `max_selections`)
- [ ] Citizenship policy configured if gating votes behind CTZN token
- [ ] `valid_choices` list confirmed for proposal model
- [ ] Client app deployed and tested with sample ballots
- [ ] Multiple validator nodes synced (for BFT fault tolerance)
- [ ] API rate limits and auth keys provisioned for production

### During Election

- [ ] Monitor `GET /api/v1/civic/elections/:id/tally` for participation rates
- [ ] Verify ballot submission error rate stays below threshold
- [ ] Check validator logs for policy validation rejections (may indicate attack attempts)
- [ ] Snapshot ledger state periodically for disaster recovery

### Post-Election

- [ ] Submit `CLOSE_ELECTION` / `CLOSE_PROPOSAL` entry
- [ ] Verify no ballots accepted after closure
- [ ] Export full audit trail (`entries/civic.election.ballot`)
- [ ] Reconcile independent tally against API tally
- [ ] Archive RocksDB snapshots for long-term retention

---

## Reference

- **Code**: `citizen-protocol/crates/ledger/src/lib.rs` — `civic_voting_policy` and `election_ballot_policy`
- **API**: `citizen-protocol/crates/api/src/lib.rs` — election and proposal handlers
- **Genesis**: `citizen-protocol/crates/node/src/main.rs` — default namespace bootstrap
- **Frontend**: `civic-voting/src/App.tsx` — multi-race ballot UI
- **Docs**: `docs/protocol/civic-voting.md` — protocol-level documentation
