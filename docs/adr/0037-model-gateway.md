# ADR 0037: A machine-local model gateway with bounded grants

## Status

Proposed. This describes a target, not functionality Ferryman provides today.

## Context

Engine configuration currently supports `env:` and `secret:` key references for HTTP
and CLI engines. Resolving a provider credential in an agent process exposes it to that
process, and provider-account totals alone do not attribute usage to an order. Unbounded
retries can exhaust an account. Ferryman needs enforceable local attribution and budgets
without requiring any particular provider or a separate inference network.

## Decision

Run one Ferryman-controlled gateway per participating machine. The worker obtains a
short-lived grant for an authorized order and passes it to the agent over a protected
local channel. The agent sends model requests to the local gateway, never a provider
credential. The gateway authenticates and meters each request before using a configured
backend. Operator-facing setup belongs in the dashboard; configuration, provider choices,
rates and paths are team-owned. Existing command-line tools may support automation.

### Identity, secrets and isolation

Each gateway has a distinct, machine-local identity and encryption key, separate from
worker and agent identities. An operator uses `ferry channel secret` to seal each backend
credential only to the gateway identity under ADR 0010; enrolling that recipient and
accessing the envelope from the gateway are implementation work. The gateway alone
unseals it in memory. Rotation seals a new version to authorized gateway identities,
switches only after a successful probe, then revokes the old provider credential and
removes obsolete recipient access. Never put credentials in agent environments, command
arguments, logs, reports or grants. Local providers that need no key need no secret.

This requires an OS security boundary: run the gateway as a separate service identity,
protect its private key and process memory from agent identities, and restrict the local
socket or named pipe to authorized workers. Loopback alone is not isolation. The worker
delivers grants through a protected channel; a gateway must not bind to a public interface
by default. On systems where agents can read the gateway's files or memory, impersonate
the worker, or act as an administrator, gateway-only secrecy cannot be claimed. Fail
closed for protected deployments until isolation is verified; document the weaker trust
boundary for any explicitly configured development mode.

### Grants, accounting and admission

A trusted Ferryman issuer signs a grant bound to the gateway audience, unique grant ID,
agent identity, project, order, engine, expiry and a cumulative spend cap in a stated
currency. The gateway validates the signature, issuer authorization, audience, validity,
revocation and current order/agent authorization on every call. The gateway, not the
caller, chooses the permitted model, price and backend from policy. A grant is not a
provider key; treat it as a secret, never log it, and revoke it on cancellation, worker
loss or detected abuse. Expiry is short; renewal requires fresh authorization and cannot
reset the order's cumulative budget. Bind grants to the local agent session using an OS
peer identity or proof of possession where available; bearer grants alone remain usable
by anyone who steals them until revocation or expiry.

Before forwarding, atomically reserve a conservative upper bound for the entire call
against a durable order budget shared by all grants and concurrent attempts on that
gateway. The bound uses an enforced maximum input and output, all billable token types,
the configured worst-case price, and any known per-call charge. Deny if a trustworthy
bound or price is unavailable, the reservation would exceed the cap, the ledger is
unavailable, or the request cannot be limited. Zero-cost backends still have call, token,
concurrency and time limits. Reservations survive restarts; completed calls settle using
provider usage and a versioned price, and release only the proven unused amount. An
ambiguous timeout, crash, missing usage or interrupted stream retains the full reservation
until reconciled; never assume an upstream call was free. If actual charges can exceed
the bound, the adapter must reject that pricing mode or impose a provider-side limit; no
local design can undo a provider charge already incurred. Cross-machine order budgets
require a single authoritative reservation service or preallocated, non-overlapping
machine sub-budgets whose sum cannot exceed the order cap; disconnected machines cannot
independently issue the full cap.

Record an append-only local audit event for every admitted and rejected call: timestamp,
request ID, grant ID, project, order, engine, selected backend and model, result, token
counts, reserved and settled cost, currency and price version. Mark unavailable usage or
cost as unknown, not zero. Never record prompts, responses, provider keys, grant values,
authorization headers or raw provider errors that may echo them. Restrict access and
retention, protect audit records against ordinary agents, and expose aggregate usage to
the operator. Reconcile estimates with provider invoices; external account activity,
pricing changes and unreported usage mean the ledger is not proof of total account spend.

### Providers, routing and failures

Adapters implement a common request, streaming, usage and error contract for
OpenAI-compatible endpoints, Ollama, Anthropic and Hone. Hone is an optional backend;
teams without it configure another backend or a local model. Provider endpoints, model
names, price schedules, credentials and tier mappings are configuration, not defaults
that assume a particular deployment. The gateway enforces allowed capabilities and
normalizes usage; it must reject features an adapter cannot account for safely. Native
CLI subscription engines which cannot use the gateway remain explicitly outside this
guarantee until an integration exists; do not claim their provider usage is metered.

`ferry route` remains the decision and explanation surface for order tier and engine
selection; its existing routing is advisory. The worker requests a grant only for the
selected eligible engine, while the gateway is the enforcement point. Extend the engine
inventory with gateway availability, backend capabilities, health, quota and budget
status, publishing no credentials or grants. Explain the selected tier and fallback
reason without exposing sensitive data. The gateway selects only configured backends
permitted for that engine and tier, and Ferryman's scheduler admits local CPU/GPU work;
the gateway is not a second scheduler.

Fallback is bounded by the same order budget, allowed tier and capability policy. Reserve
each attempt separately, including any uncertain prior attempt. Authentication, invalid
request, exhausted budget and policy denial do not trigger blind retries. Transient
failures use bounded attempts, deadlines, exponential backoff with jitter and a circuit
breaker; quota exhaustion marks that backend unavailable until its reset or a controlled
probe. Use idempotency keys only where the provider actually guarantees them; otherwise
assume a timed-out call may have been charged. No fallback or renewal resets the retry or
spend budget. A gateway outage fails closed rather than silently using direct credentials.

### Migration

1. Inventory configured HTTP engines and CLI integrations by reference and capability,
   without displaying secret values. Identify unsupported subscription and direct-call
   paths; baseline provider account usage separately.
2. Provision the isolated gateway and its identity. An authorized operator re-seals or
   rotates each provider credential to that identity through the channel vault. Existing
   agent recipients remain a risk until access is removed and the provider key rotated;
   changing recipient lists cannot make an already disclosed key secret again.
3. Configure adapters, rates, policies, quotas and local budgets. Run a bounded canary
   through the gateway and verify attribution, concurrent cap enforcement, fail-closed
   accounting and provider reconciliation. Migrate one engine and its callers at a time,
   issuing short-lived grants and removing its `env:`/`secret:` provider-key injection.
4. Disable direct provider access and retire old credentials after all relevant callers
   pass verification. Report unsupported paths and remaining direct access explicitly;
   do not claim complete isolation while agents can still use old keys. Roll back an
   engine's routing configuration if needed, but do not re-expose a revoked key.

### Threat model and limits

- **Compromised agent:** can spend its authorized remaining budget, send arbitrary
  prompts to permitted backends, and leak data available to it. It cannot read gateway
  credentials or obtain broader grants if the issuer and OS boundary hold. Revoke its
  grant, stop its session and investigate; gateway isolation is not a sandbox for its data.
- **Leaked grant:** usable by the thief within its audience, lifetime and remaining cap,
  unless session binding blocks reuse. Revoke it and deny renewal; durable shared accounting
  prevents parallel copies from each receiving the full cap. A local administrator or
  compromised gateway/issuer defeats these controls.
- **Runaway retries:** durable reservations, a cumulative order cap, retry limits,
  backoff and a circuit breaker bound cost and request rate across restarts and fallback.
  Unknown outcomes retain reservations, trading availability for a reliable ceiling.

## Consequences and follow-up orders

This introduces a local service, an OS isolation requirement, and a durable accounting
dependency. Pricing or usage uncertainty can block work; conservative reservations may
require operator reconciliation. The design requires validation against each provider's
actual billing and limit semantics before claiming a hard monetary cap.

| Order ID | Size | Deliverable |
| --- | --- | --- |
| `gateway-identity` | medium | Gateway service identity, vault recipient enrollment and OS isolation tests. |
| `gateway-grants` | large | Signed grants, revocation and durable atomic budget reservations, including crash and concurrency tests. |
| `gateway-adapters` | large | Accountable provider adapters, pricing, streaming and conservative failure handling. |
| `gateway-routing` | medium | Route and inventory integration, scheduler admission and bounded fallback tests. |
| `gateway-migration` | medium | Dashboard setup, credential rotation, staged migration and operator documentation. |
