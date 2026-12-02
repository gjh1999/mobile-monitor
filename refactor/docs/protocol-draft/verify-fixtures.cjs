#!/usr/bin/env node
'use strict';

// Recompute the B0 fixture hashes and canonical request digests from real bytes,
// cross-check the fault-case expectations, and require every value to appear in
// the protocol documents. No third-party dependencies.

const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');

const DIR = __dirname;
const fixture = JSON.parse(fs.readFileSync(path.join(DIR, 'fixtures.json'), 'utf8'));

let passed = 0;
let failed = 0;

function check(name, condition, detail) {
  if (condition) {
    passed += 1;
    console.log(`PASS  ${name}`);
  } else {
    failed += 1;
    console.log(`FAIL  ${name}${detail ? ` — ${detail}` : ''}`);
  }
}

function sha256(buffer) {
  return crypto.createHash('sha256').update(buffer).digest('hex');
}

// Sorted keys, no whitespace, UTF-8. Mirrors the rule in protocol-v0.md section 3.2.
function canonical(value) {
  if (Array.isArray(value)) {
    return `[${value.map(canonical).join(',')}]`;
  }
  if (value !== null && typeof value === 'object') {
    return `{${Object.keys(value)
      .sort()
      .map((key) => `${JSON.stringify(key)}:${canonical(value[key])}`)
      .join(',')}}`;
  }
  return JSON.stringify(value);
}

const OPERATION_FIELDS = {
  'file.created': ['type', 'path', 'base_version', 'sha256', 'size'],
  'file.updated': ['type', 'path', 'base_version', 'sha256', 'size'],
  'file.deleted': ['type', 'path', 'base_version'],
  'file.renamed': ['type', 'from_path', 'from_base_version', 'path', 'base_version', 'sha256', 'size'],
};

function requestDigest(operation) {
  const body = {};
  const fields = OPERATION_FIELDS[operation.type];
  if (!fields) throw new Error(`Unsupported operation type: ${operation.type}`);
  for (const key of fields) {
    if (operation[key] !== undefined && operation[key] !== null) body[key] = operation[key];
  }
  const canonicalRequest = {
    workspace_id: fixture.workspace.workspace_id,
    device_id: operation.device_id,
    branch: operation.branch,
    operation_id: operation.operation_id,
    operation: body,
  };
  return sha256(Buffer.from(canonical(canonicalRequest), 'utf8'));
}

function contentFor(key) {
  return fixture.contents[key];
}

// --- Contents ---------------------------------------------------------------

for (const [key, content] of Object.entries(fixture.contents)) {
  const bytes = Buffer.from(content.text, 'utf8');
  check(`content ${key}: size ${content.size}`, bytes.length === content.size, `actual ${bytes.length}`);
  const digest = sha256(bytes);
  check(`content ${key}: sha256`, digest === content.sha256, `actual ${digest}`);
}

const initialContent = contentFor(fixture.initial.path.content_key);
check(
  'initial path p points at v7 bytes',
  fixture.initial.path.version === 7 &&
    initialContent.sha256 === fixture.initial.path.sha256 &&
    initialContent.size === fixture.initial.path.size,
);
check(
  'initial fixture records the q tombstone',
  fixture.initial.tombstones.some(
    (entry) => entry.path === 'q' && entry.version === 2 && entry.deleted === true,
  ),
);

// --- Operations and canonical request digests -------------------------------

for (const [key, operation] of Object.entries(fixture.operations)) {
  if (operation.content_key === null) {
    check(
      `${key}: delete operation carries no content object`,
      operation.type === 'file.deleted' && operation.sha256 === null && operation.size === 0,
    );
  } else {
    const content = contentFor(operation.content_key);
    check(`${key}: content key ${operation.content_key} exists`, Boolean(content));
    if (content) {
      check(`${key}: sha256 matches content`, operation.sha256 === content.sha256);
      check(`${key}: size matches content`, operation.size === content.size);
    }
  }
  const digest = requestDigest(operation);
  check(
    `${key}: canonical request_digest`,
    digest === operation.request_digest,
    `actual ${digest}`,
  );
  if (operation.committed) {
    check(
      `${key}: committed result version`,
      operation.committed.result_version === operation.base_version + 1,
    );
    const event = fixture.events[String(operation.committed.event_seq)];
    check(`${key}: committed event exists`, Boolean(event));
    if (event) {
      check(`${key}: event content matches operation`, event.content_key === operation.content_key);
      check(`${key}: event new_version matches result`, event.new_version === operation.committed.result_version);
    }
  }
}

// --- Events -----------------------------------------------------------------

for (const [seq, event] of Object.entries(fixture.events)) {
  const content = contentFor(event.content_key);
  check(`event ${seq}: seq matches key`, event.seq === Number(seq));
  check(`event ${seq}: event_id`, event.event_id === `evt_W_files_${seq}`);
  check(`event ${seq}: content exists`, Boolean(content));
  if (content) {
    check(`event ${seq}: sha256 matches content`, event.sha256 === content.sha256);
    check(`event ${seq}: size matches content`, event.size === content.size);
  }
  check(`event ${seq}: new_version = base_version + 1`, event.new_version === event.base_version + 1);
}

check(
  'event 41 is the op-1 commit',
  fixture.events['41'].seq === fixture.operations['op-1'].committed.event_seq,
);
check(
  'event 42 is the op-2 commit',
  fixture.events['42'].seq === fixture.operations['op-2'].committed.event_seq,
);
check(
  'event 43 is the op-3 commit',
  fixture.events['43'].seq === fixture.operations['op-3'].committed.event_seq,
);

// --- Snapshot ---------------------------------------------------------------

const snapshot = fixture.snapshot;
check('snapshot seq is 42', snapshot.snapshot_seq === 42);
const snapshotP = snapshot.entries.find((entry) => entry.path === 'p');
const snapshotQ = snapshot.entries.find((entry) => entry.path === 'q');
check('snapshot has path p', Boolean(snapshotP));
check(
  'snapshot has path q tombstone at version 2',
  Boolean(snapshotQ) && snapshotQ.deleted === true && snapshotQ.version === 2,
);
if (snapshotP) {
  const content = contentFor(snapshotP.content_key);
  check('snapshot p version 9', snapshotP.version === 9);
  check('snapshot p sha256 matches v9', snapshotP.sha256 === content.sha256);
}

// --- Fault-case expectations ------------------------------------------------

const cases = fixture.fault_cases;
const initial = fixture.initial;
const op1 = fixture.operations['op-1'];

check(
  'G1 before retry keeps p at version 7',
  cases.G1.expected_before_retry.path_version === initial.path.version,
);
check(
  'G1 before retry keeps files head at 40',
  cases.G1.expected_before_retry.head_seq === initial.head_seq,
);
check(
  'G1 retry commits exactly one version and one event',
  cases.G1.retry.result_version === initial.path.version + 1 &&
    cases.G1.retry.event_seq === initial.head_seq + 1 &&
    cases.G1.retry.event_count_delta === 1,
);
check('G1 retry reuses op-1', cases.G1.retry.operation_id === op1.operation_id);
check(
  'G1 ACK 41 forbidden before apply, allowed after apply',
  cases.G1.ack.before_apply_forbidden.includes(41) &&
    cases.G1.ack.after_apply_allowed.includes(41),
);

check('G2 replay is flagged as replayed', cases.G2.expected.replayed === true);
check(
  'G2 replay does not duplicate the event',
  cases.G2.expected.event_seq === op1.committed.event_seq &&
    cases.G2.expected.event_count_delta === 1,
);
check(
  'G2 ACK 41 only after apply; duplicate event ignored',
  cases.G2.ack.after_apply_allowed.includes(41) &&
    cases.G2.ack.duplicate_events_ignored.includes(41),
);

check('G3 rejects with 409', cases.G3.expected_http === 409);
check('G3 error is operation_id_conflict', cases.G3.expected_error_code === 'operation_id_conflict');
check(
  'G3 existing digest is op-1',
  cases.G3.existing_request_digest === op1.request_digest,
);
check(
  'G3 submitted digests match the two variants',
  cases.G3.submitted_request_digests.alt_bytes === fixture.operations['op-1-alt-bytes'].request_digest &&
    cases.G3.submitted_request_digests.alt_base === fixture.operations['op-1-alt-base'].request_digest,
);
check(
  'G3 server state unchanged',
  cases.G3.server_unchanged.path_version === op1.committed.result_version &&
    cases.G3.server_unchanged.head_seq === op1.committed.event_seq,
);

check('G4 rejects with 403', cases.G4.expected_http === 403);
check('G4 error is lease_fenced', cases.G4.expected_error_code === 'lease_fenced');
check(
  'G4 current fence is newer than submitted fence',
  cases.G4.submitted_fencing_token < cases.G4.current_fencing_token,
);
check(
  'G4 version and head unchanged',
  cases.G4.server_unchanged.path_version === initial.path.version &&
    cases.G4.server_unchanged.head_seq === initial.head_seq,
);
check('G4 ACK 40 is a no-op', cases.G4.ack.noop_allowed.includes(initial.b_last_ack_seq));

check(
  'G5 cursor stays at 40 before recovery',
  cases.G5.expected_before_recovery.b_cursor === initial.b_last_ack_seq,
);
check(
  'G5 path stays at version 7 before recovery',
  cases.G5.expected_before_recovery.path_version === initial.path.version,
);
check(
  'G5 ACK 41 forbidden before disk write, allowed after',
  cases.G5.ack.before_apply_forbidden.includes(41) &&
    cases.G5.ack.after_apply_allowed.includes(41),
);
check(
  'G5 recovery advances cursor to 41 with v8 bytes',
  cases.G5.after_recovery.b_cursor === op1.committed.event_seq &&
    cases.G5.after_recovery.path_version === op1.committed.result_version &&
    cases.G5.after_recovery.content_key === 'v8',
);

check('G6 returns 410', cases.G6.expected_http === 410);
check('G6 error is history_expired', cases.G6.expected_error_code === 'history_expired');
check(
  'G6 snapshot_seq is not older than after_seq',
  cases.G6.snapshot_seq >= cases.G6.after_seq,
);
check(
  'G6 snapshot seq matches the pinned snapshot',
  cases.G6.snapshot_seq === snapshot.snapshot_seq,
);
check(
  'G6 snapshot p is version 9 / v9',
  cases.G6.snapshot_entries.p.version === 9 &&
    cases.G6.snapshot_entries.p.content_key === 'v9',
);
check('G6 snapshot q is a tombstone', cases.G6.snapshot_entries.q.deleted === true);
check(
  'G6 ACKs snapshot 42 and then event 43',
  cases.G6.reconciliation_ack.includes(42) &&
    cases.G6.new_event_seq_after_snapshot === 43 &&
    cases.G6.new_event_seq_after_snapshot === snapshot.snapshot_seq + 1,
);
check(
  'G6 final cursor and bytes',
  cases.G6.final_cursor === 43 && cases.G6.final_content_key === 'v10',
);

// --- Supplementary cases (owner rework decision 2026-12-02) -----------------

const supp = fixture.supplementary_cases;
const s1 = supp.S1;
const s2 = supp.S2;

check(
  'S1 starts from the q tombstone at version 2',
  fixture.initial.tombstones.some(
    (entry) => entry.path === s1.start.path && entry.version === s1.start.version,
  ) && s1.start.deleted === true,
);
check(
  'S1 stale base 0 is rejected against the tombstone',
  s1.stale_base.expected_http === 409 &&
    s1.stale_base.expected_error_code === 'base_version_mismatch' &&
    s1.stale_base.current_version === s1.start.version &&
    s1.stale_base.current_deleted === true,
);
check('S1 stale base produces no event', s1.stale_base.event_count_delta === 0);
check(
  'S1 recreation continues from the tombstone version',
  s1.success.base_version === s1.start.version &&
    s1.success.new_version === s1.start.version + 1 &&
    s1.success.event_seq === s1.start.head_seq + 1 &&
    s1.success.event_count_delta === 1 &&
    s1.success.content_key === 'q3',
);
check(
  'S1 recreated content is q3',
  fixture.operations['op-5'].content_key === 'q3' &&
    fixture.operations['op-5'].sha256 === fixture.contents.q3.sha256,
);
check(
  'S1 delete needs no content object and advances the tombstone',
  s1.delete.object_upload_required === false &&
    s1.delete.base_version === s1.success.new_version &&
    s1.delete.new_version === s1.success.new_version + 1 &&
    s1.delete.event_seq === s1.success.event_seq + 1 &&
    s1.delete.event_count_delta === 1,
);
check(
  'S1 delete request carries no sha256/size',
  fixture.operations['op-9'].type === 'file.deleted' &&
    fixture.operations['op-9'].content_key === null &&
    fixture.operations['op-9'].sha256 === null,
);
check(
  'S2 reacquisition keeps the same device but issues a new lease and token',
  s2.new_lease.device_id === s2.old_lease.device_id &&
    s2.new_lease.fencing_token > s2.old_lease.fencing_token &&
    s2.new_lease.lease_id !== s2.old_lease.lease_id,
);
check(
  'S2 old lease is rejected and produces no event',
  s2.old_lease_submit.expected_http === 403 &&
    s2.old_lease_submit.expected_error_code === 'lease_fenced' &&
    s2.old_lease_submit.event_count_delta === 0 &&
    fixture.operations['op-8'].request_digest !== fixture.operations['op-7'].request_digest,
);
check(
  'S2 new lease submits exactly once',
  s2.new_lease_submit.expected_http === 200 &&
    s2.new_lease_submit.result_version === fixture.initial.path.version + 1 &&
    s2.new_lease_submit.event_seq === fixture.initial.head_seq + 1 &&
    s2.new_lease_submit.event_count_delta === 1,
);
check(
  'S2 restart keeps old lease rejected and new lease valid',
  s2.after_restart.old_lease_rejected === true &&
    s2.after_restart.new_lease_valid === true &&
    s2.after_restart.receipt_persisted === true,
);

// --- Document cross-checks --------------------------------------------------

const docs = ['README.md', 'protocol-v0.md', 'fault-cases.md', 'handoff-p3.md']
  .map((name) => fs.readFileSync(path.join(DIR, name), 'utf8'))
  .join('\n');

for (const content of Object.values(fixture.contents)) {
  check(`docs contain content hash ${content.sha256.slice(0, 12)}…`, docs.includes(content.sha256));
}
for (const [key, operation] of Object.entries(fixture.operations)) {
  check(`docs contain ${key} request_digest`, docs.includes(operation.request_digest));
}
check('docs contain protocol version', docs.includes(fixture.protocol_version));

for (const name of ['README.md', 'protocol-v0.md', 'fault-cases.md', 'handoff-p3.md']) {
  const text = fs.readFileSync(path.join(DIR, name), 'utf8');
  const blocks = [...text.matchAll(/```json\n([\s\S]*?)```/g)];
  let invalid = 0;
  for (const block of blocks) {
    try {
      JSON.parse(block[1]);
    } catch {
      invalid += 1;
    }
  }
  check(`${name}: ${blocks.length} fenced JSON blocks parse`, invalid === 0, `${invalid} invalid`);
}

// --- Summary ----------------------------------------------------------------

console.log('');
console.log(`${passed} checks passed, ${failed} failed.`);
if (failed === 0) {
  console.log('ALL CHECKS PASSED');
  process.exitCode = 0;
} else {
  console.log('FAILED');
  process.exitCode = 1;
}
