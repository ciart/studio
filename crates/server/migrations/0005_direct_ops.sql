CREATE TABLE direct_ops (
  document_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  participant INTEGER NOT NULL,
  digest TEXT NOT NULL,
  actions INTEGER NOT NULL,
  data TEXT NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY (document_id, seq)
);
CREATE UNIQUE INDEX direct_ops_digest ON direct_ops (document_id, participant, digest);
CREATE TABLE direct_tiles (
  document_id TEXT NOT NULL,
  hash TEXT NOT NULL,
  pinned INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (document_id, hash)
);
ALTER TABLE documents ADD COLUMN room_head INTEGER NOT NULL DEFAULT 0;
CREATE TABLE direct_revisions (
  document_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  key TEXT NOT NULL,
  user_id TEXT NOT NULL,
  bytes INTEGER NOT NULL,
  hashes TEXT NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY (document_id, seq)
);
CREATE TABLE direct_devices (
  document_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  device TEXT NOT NULL,
  number INTEGER NOT NULL,
  PRIMARY KEY (document_id, user_id, device)
);
CREATE UNIQUE INDEX direct_devices_number ON direct_devices (document_id, number);
