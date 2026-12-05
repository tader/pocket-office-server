CREATE TABLE IF NOT EXISTS agent_profiles(source TEXT PRIMARY KEY,scope TEXT NOT NULL UNIQUE,binding TEXT NOT NULL,capabilities TEXT NOT NULL,updated INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS agent_sessions(id TEXT PRIMARY KEY,scope TEXT NOT NULL,remote TEXT NOT NULL,canonical TEXT NOT NULL,title TEXT NOT NULL,history TEXT NOT NULL DEFAULT '{}',revision INTEGER NOT NULL DEFAULT 0,UNIQUE(scope,remote));
CREATE TABLE IF NOT EXISTS agent_runs(id TEXT PRIMARY KEY,scope TEXT NOT NULL,session TEXT NOT NULL,remote TEXT NOT NULL,value TEXT NOT NULL,after_seq INTEGER NOT NULL DEFAULT -1,upstream_revision INTEGER NOT NULL DEFAULT 0,revision INTEGER NOT NULL DEFAULT 0,watermark INTEGER NOT NULL DEFAULT 0,next_poll INTEGER NOT NULL DEFAULT 0,UNIQUE(scope,remote));
CREATE TABLE IF NOT EXISTS agent_actions(op TEXT PRIMARY KEY,scope TEXT NOT NULL,source TEXT NOT NULL,kind TEXT NOT NULL,args TEXT NOT NULL,receipt TEXT NOT NULL,status TEXT NOT NULL,claim TEXT UNIQUE);
CREATE TABLE IF NOT EXISTS agent_events(cursor INTEGER PRIMARY KEY AUTOINCREMENT,run TEXT NOT NULL,seq INTEGER NOT NULL,value TEXT NOT NULL,bytes INTEGER NOT NULL,UNIQUE(run,seq));
CREATE INDEX IF NOT EXISTS agent_event_replay ON agent_events(run,cursor);
CREATE INDEX IF NOT EXISTS agent_run_poll ON agent_runs(next_poll);
-- SQLite indexes carry rowid as their final key: reverse traversal gives stable
-- newest-admission-first pages without decoding historic run payloads.
CREATE INDEX IF NOT EXISTS agent_session_runs ON agent_runs(session);
