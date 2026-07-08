-- The schema annex: the tables this app materializes and exports. Rows are keyed by event
-- id, so at-least-once redelivery is idempotent; a schema change is a new schema.sql plus
-- drop-and-replay, never a migration.
CREATE TABLE reading (
  event_offset BIGINT PRIMARY KEY,
  site TEXT NOT NULL,
  kwh BIGINT NOT NULL
);
