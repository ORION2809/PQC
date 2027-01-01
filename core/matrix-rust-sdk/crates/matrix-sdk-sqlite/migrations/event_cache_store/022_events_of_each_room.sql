-- Not part of the upstream SDK: the homeserver gives out the event IDs. If it gives the same one
-- to events of two rooms, the one that was written last stood in the place of the other, and a
-- message showed up in a room that it was never sent to. So each room has its own.
CREATE TABLE "new_events" (
    "room_id" BLOB NOT NULL,
    "event_id" BLOB NOT NULL,
    "event_type" BLOB NOT NULL,
    "session_id" BLOB NULL,
    "content" BLOB NOT NULL,
    "relates_to" BLOB,
    "rel_type" BLOB,
    "timestamp" INTEGER,
    "state_key" BLOB NULL,

    PRIMARY KEY (room_id, event_id)
)
WITHOUT ROWID;

INSERT INTO "new_events"
    ("room_id", "event_id", "event_type", "session_id", "content", "relates_to", "rel_type", "timestamp", "state_key")
    SELECT "room_id", "event_id", "event_type", "session_id", "content", "relates_to", "rel_type", "timestamp", "state_key"
    FROM "events";

DROP TABLE "events";
ALTER TABLE "new_events" RENAME TO "events";

CREATE INDEX "relates_to_idx"
    ON "events" ("room_id", "relates_to");
CREATE INDEX "relates_to_rel_type_idx"
    ON "events" ("room_id", "relates_to", "rel_type");
CREATE INDEX "event_type_index"
    ON "events" ("room_id", "event_type", "session_id");
CREATE INDEX "events_timestamp_idx"
    ON "events" ("room_id", "timestamp");
CREATE INDEX "events_state_key_timestamp_idx"
    ON "events" ("room_id", "state_key", "timestamp");
CREATE INDEX "events_room_session_idx"
    ON "events" ("room_id", "session_id");
