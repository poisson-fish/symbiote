CREATE TABLE IF NOT EXISTS accounts (
    name TEXT PRIMARY KEY, uid TEXT UNIQUE NOT NULL, owner INTEGER NOT NULL,
    invite TEXT UNIQUE, expiry INTEGER, credential BLOB UNIQUE, passkey TEXT
);
CREATE TABLE IF NOT EXISTS clients (
    id TEXT PRIMARY KEY, digest TEXT UNIQUE NOT NULL, actor TEXT NOT NULL REFERENCES accounts(name),
    label TEXT NOT NULL, segment TEXT, expires INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS grants (
    actor TEXT NOT NULL REFERENCES accounts(name), segment TEXT NOT NULL,
    worker TEXT NOT NULL, permission TEXT NOT NULL, PRIMARY KEY(actor,segment,worker,permission)
);
CREATE INDEX IF NOT EXISTS workspace_web_grants ON grants(worker,permission)
    WHERE permission IN ('web_search','fetch_page','browser');
CREATE TABLE IF NOT EXISTS workers (
    name TEXT PRIMARY KEY, fingerprint TEXT UNIQUE NOT NULL, cert BLOB NOT NULL,
    invite TEXT, expires INTEGER,
    binding TEXT UNIQUE NOT NULL DEFAULT (lower(hex(randomblob(16))))
);
-- An enrollment authenticates a connection. Each advertised folder has its
-- own immutable binding for sessions and a separate grant namespace.
CREATE TABLE IF NOT EXISTS workspaces (
    name TEXT PRIMARY KEY, machine TEXT NOT NULL REFERENCES workers(name) ON DELETE CASCADE,
    binding TEXT UNIQUE NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    root TEXT NOT NULL, label TEXT NOT NULL, directory TEXT UNIQUE,
    enabled INTEGER NOT NULL DEFAULT 1, UNIQUE(machine,root)
);
CREATE TRIGGER IF NOT EXISTS retire_workspace AFTER DELETE ON workspaces
BEGIN
    DELETE FROM grants WHERE worker=OLD.name;
END;
CREATE VIEW IF NOT EXISTS available_workspaces AS
    SELECT w.* FROM workspaces w JOIN workers m ON w.machine=m.name WHERE m.invite IS NULL;
-- A gateway-side ceiling applies to every principal, including on paired workers.
CREATE TABLE IF NOT EXISTS workspace_tools (
    binding TEXT PRIMARY KEY REFERENCES workspaces(binding) ON DELETE CASCADE,
    policy TEXT NOT NULL
);
-- An independent identity namespace. Worker permissions never join these rows.
CREATE TABLE IF NOT EXISTS providers (
    name TEXT PRIMARY KEY, fingerprint TEXT UNIQUE NOT NULL, cert BLOB NOT NULL,
    invite TEXT, expires INTEGER,
    binding TEXT UNIQUE NOT NULL DEFAULT (lower(hex(randomblob(16))))
);
CREATE TABLE IF NOT EXISTS machine_providers (
    machine TEXT PRIMARY KEY REFERENCES workers(name) ON DELETE CASCADE,
    provider TEXT UNIQUE NOT NULL REFERENCES providers(name) ON DELETE CASCADE
);
CREATE TRIGGER IF NOT EXISTS unlink_publisher AFTER DELETE ON machine_providers
BEGIN
    DELETE FROM providers WHERE name=OLD.provider;
    DELETE FROM grants WHERE substr(permission,1,length(OLD.provider)+7)='model-'||OLD.provider||'/';
END;
CREATE TABLE IF NOT EXISTS provider_grants (
    provider TEXT NOT NULL REFERENCES providers(name) ON DELETE CASCADE,
    uid TEXT NOT NULL REFERENCES accounts(uid) ON DELETE CASCADE,
    PRIMARY KEY(provider,uid)
);
-- Each workspace exports one fixed root. The source of every event, extracted
-- checkpoint and output is the immutable scope joined via session.
CREATE TABLE IF NOT EXISTS scopes (
    session TEXT PRIMARY KEY REFERENCES sessions(id), owner TEXT NOT NULL,
    segment TEXT NOT NULL, worker TEXT NOT NULL, root TEXT NOT NULL,
    profile TEXT NOT NULL, destination TEXT NOT NULL, outputs INTEGER NOT NULL DEFAULT 0,
    -- NULL for direct profiles. Keep this immutable enrollment identity even
    -- after unpairing. destination is the revision pinned at session creation.
    provider_binding TEXT,
    -- A cursor can resume only within the same version of the transcript.
    generation INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS shares (
    session TEXT NOT NULL REFERENCES scopes(session), actor TEXT NOT NULL REFERENCES accounts(name),
    role TEXT NOT NULL CHECK(role IN ('view','contribute')), PRIMARY KEY(session,actor)
);
-- Model replies can quote worker facts. Retain the required source grants,
-- never the sampled values, for authorization of later readers and turns.
CREATE TABLE IF NOT EXISTS worker_context_sources (
    session TEXT NOT NULL REFERENCES scopes(session) ON DELETE CASCADE,
    permission TEXT NOT NULL, PRIMARY KEY(session,permission)
);
-- Fleet data in this chat is scoped to the machine owner.
CREATE TABLE IF NOT EXISTS agent_sources (
    session TEXT PRIMARY KEY REFERENCES scopes(session) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS turns (
    run TEXT PRIMARY KEY REFERENCES runs(id), actor TEXT NOT NULL, client TEXT NOT NULL,
    profile TEXT NOT NULL, day INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS fleet_turns (
    id TEXT PRIMARY KEY, peer TEXT NOT NULL, profile TEXT NOT NULL, day INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS calls (
    call TEXT PRIMARY KEY, run TEXT NOT NULL REFERENCES turns(run), worker TEXT NOT NULL, root TEXT NOT NULL,
    status TEXT NOT NULL, time_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS settings (name TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS turn_quota ON turns(actor,profile,day);
CREATE INDEX IF NOT EXISTS fleet_turn_quota ON fleet_turns(profile,day);
CREATE INDEX IF NOT EXISTS pending_calls ON calls(worker,root,status);
CREATE INDEX IF NOT EXISTS session_runs ON runs(session);
CREATE INDEX IF NOT EXISTS scoped_sessions ON scopes(segment,owner);

-- Explicit operations outside chat. Never retain file bytes or screen data.
CREATE TABLE IF NOT EXISTS operations (
    call TEXT PRIMARY KEY, actor TEXT NOT NULL, client TEXT NOT NULL,
    segment TEXT NOT NULL, source TEXT NOT NULL, destination TEXT NOT NULL,
    tool TEXT NOT NULL, revision TEXT NOT NULL, expires INTEGER NOT NULL,
    status TEXT NOT NULL
);

-- The scope includes the initiating person, segment, workspace binding and model destination.
CREATE TABLE IF NOT EXISTS prompt_versions (
    scope TEXT NOT NULL, revision INTEGER NOT NULL, mode TEXT NOT NULL,
    profile TEXT NOT NULL, addendum TEXT NOT NULL, reason TEXT NOT NULL,
    time_ms INTEGER NOT NULL, PRIMARY KEY(scope,revision)
);
CREATE TABLE IF NOT EXISTS prompt_pins (
    run TEXT PRIMARY KEY REFERENCES runs(id) ON DELETE CASCADE,
    scope TEXT NOT NULL, revision INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS prompt_reviews (
    id TEXT PRIMARY KEY, scope TEXT NOT NULL, base INTEGER NOT NULL,
    addendum TEXT NOT NULL, reason TEXT NOT NULL, decision TEXT NOT NULL, time_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS prompt_inbox ON prompt_reviews(scope,decision);

-- Personal organization never changes a session's immutable target or grants.
CREATE TABLE IF NOT EXISTS collections (
    id TEXT PRIMARY KEY, actor TEXT NOT NULL REFERENCES accounts(name), segment TEXT NOT NULL,
    worker TEXT NOT NULL REFERENCES workspaces(name) ON DELETE CASCADE, root TEXT NOT NULL, label TEXT NOT NULL,
    UNIQUE(actor,segment,worker,label)
);
CREATE TABLE IF NOT EXISTS chat_views (
    session TEXT NOT NULL REFERENCES scopes(session) ON DELETE CASCADE,
    actor TEXT NOT NULL REFERENCES accounts(name), title TEXT,
    collection TEXT REFERENCES collections(id) ON DELETE SET NULL,
    pinned INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(session,actor)
);

-- Single-use, local approvals. Recovery rotates the account UID.
CREATE TABLE IF NOT EXISTS browser_invites (
    uid TEXT PRIMARY KEY, digest TEXT UNIQUE NOT NULL, expires INTEGER NOT NULL
);

-- A local grant binds one verified Nexus identity to one local user.
-- Revoking its client also disconnects every active stream for that grant.
CREATE TABLE IF NOT EXISTS nexus_access (
    origin TEXT NOT NULL, principal TEXT NOT NULL,
    uid TEXT UNIQUE NOT NULL REFERENCES accounts(uid) ON DELETE CASCADE,
    client TEXT UNIQUE NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    PRIMARY KEY(origin,principal)
);

-- Locally approved, proof-of-possession browser keys are independent of
-- localhost passkeys. An invitation by itself never registers an account.
CREATE VIEW IF NOT EXISTS registered_accounts AS
SELECT name,uid FROM accounts a WHERE passkey IS NOT NULL OR EXISTS (
    SELECT 1 FROM clients c WHERE c.actor=a.name AND c.segment IS NULL
      AND c.label IN ('nexus-browser','nexus-account') AND c.expires>unixepoch('subsec')*1000
);

-- Keys live in separate owner-only files. Account recovery invalidates access.
CREATE TABLE IF NOT EXISTS browser_profiles (
    id TEXT PRIMARY KEY, uid TEXT NOT NULL, segment TEXT NOT NULL, config TEXT NOT NULL,
    key_id TEXT UNIQUE, version TEXT NOT NULL, binding TEXT UNIQUE NOT NULL
);

-- Keys authorize only management. Deleting the account link also revokes all
-- of its approved browsers. Neither recovery nor re-enrollment restores them.
CREATE TABLE IF NOT EXISTS management_keys (
    client TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    fingerprint TEXT PRIMARY KEY, approved INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS managed_members (
    uid TEXT PRIMARY KEY REFERENCES accounts(uid) ON DELETE CASCADE,
    account TEXT UNIQUE NOT NULL
);

-- Immutable selections. A new account UID cannot inherit a previous user's
-- automation. Turns keep their exact selection, even after a template changes.
CREATE TABLE IF NOT EXISTS approval_settings (
    uid TEXT PRIMARY KEY, settings TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS session_profiles (
    id INTEGER PRIMARY KEY, session TEXT NOT NULL REFERENCES scopes(session) ON DELETE CASCADE,
    uid TEXT NOT NULL, actor TEXT NOT NULL, profile TEXT NOT NULL, previous TEXT,
    time_ms INTEGER NOT NULL, after_seq INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS session_profile_lookup ON session_profiles(session,uid,id);
CREATE TABLE IF NOT EXISTS run_profiles (
    run TEXT PRIMARY KEY REFERENCES runs(id) ON DELETE CASCADE, profile TEXT NOT NULL
);
-- A cursor over display records only. Replacing a reference gives it a newer
-- cursor without copying the approval, its arguments or any tool output.
CREATE TABLE IF NOT EXISTS approval_feed (
    id INTEGER PRIMARY KEY AUTOINCREMENT, session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    call TEXT UNIQUE REFERENCES approvals(call) ON DELETE CASCADE,
    change_id INTEGER UNIQUE REFERENCES session_profiles(id) ON DELETE CASCADE,
    turn TEXT UNIQUE REFERENCES run_profiles(run) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS approval_cursor ON approval_feed(session,id);
CREATE TRIGGER IF NOT EXISTS publish_proposal AFTER INSERT ON approvals BEGIN
    INSERT INTO approval_feed(session,call) SELECT session,NEW.call FROM runs WHERE id=NEW.run;
END;
CREATE TRIGGER IF NOT EXISTS publish_decision AFTER UPDATE OF decision,outcome,finished_ms ON approvals BEGIN
    DELETE FROM approval_feed WHERE call=NEW.call;
    INSERT INTO approval_feed(session,call) SELECT session,NEW.call FROM runs WHERE id=NEW.run;
END;
CREATE TRIGGER IF NOT EXISTS publish_selection AFTER INSERT ON session_profiles BEGIN
    INSERT INTO approval_feed(session,change_id) VALUES(NEW.session,NEW.id);
END;
CREATE TRIGGER IF NOT EXISTS publish_turn_profile AFTER INSERT ON run_profiles BEGIN
    INSERT INTO approval_feed(session,turn) SELECT session,NEW.run FROM runs WHERE id=NEW.run;
END;
INSERT INTO approval_feed(session,call)
    SELECT r.session,a.call FROM approvals a JOIN runs r ON r.id=a.run
    WHERE NOT EXISTS (SELECT 1 FROM approval_feed f WHERE f.call=a.call);

-- A child keeps its own event journal, approvals and immutable destination.
-- The originating call is also the request ID on the receiving session.
-- Keep request IDs after content deletion so a retry cannot duplicate work.
CREATE TABLE IF NOT EXISTS agent_turns (
    parent_session TEXT NOT NULL REFERENCES sessions(id),
    parent_run TEXT NOT NULL REFERENCES runs(id),
    call TEXT UNIQUE NOT NULL,
    child_session TEXT NOT NULL REFERENCES sessions(id),
    child_run TEXT PRIMARY KEY REFERENCES runs(id),
    state TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    CHECK (parent_session != child_session AND parent_run != child_run)
);
CREATE INDEX IF NOT EXISTS agent_children ON agent_turns(parent_session,child_session);
CREATE INDEX IF NOT EXISTS agent_parent ON agent_turns(child_session);
CREATE TRIGGER IF NOT EXISTS remove_agent_content AFTER DELETE ON scopes BEGIN
    UPDATE agent_turns SET summary='' WHERE child_session=OLD.session OR parent_session=OLD.session;
END;

-- A keeps the normal agent_turns journal and a pinned remote address. A
-- missing binding after a lost first receipt must never become a local turn.
CREATE TABLE IF NOT EXISTS agent_destinations (
    session TEXT PRIMARY KEY REFERENCES scopes(session) ON DELETE CASCADE,
    machine TEXT NOT NULL, target TEXT NOT NULL, binding TEXT
);
-- B claims each request before any filesystem effects. Session/turn keys
-- survive crashes and deletion. No user text or credentials in this ledger.
CREATE TABLE IF NOT EXISTS agent_origins (
    session TEXT PRIMARY KEY, parent TEXT NOT NULL, source TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS agent_requests (
    request TEXT PRIMARY KEY, session TEXT NOT NULL REFERENCES agent_origins(session),
    parent_run TEXT NOT NULL, source_run TEXT NOT NULL UNIQUE
);
