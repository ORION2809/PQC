-- Not part of the upstream SDK: whoever gets a room key can send it on as one of another room, and
-- then it took the place of the first one. What was written with it couldn't be read any more. So
-- each room has its own.
CREATE TABLE "new_inbound_group_session" (
    "session_id" BLOB NOT NULL,
    "room_id" BLOB NOT NULL,
    "backed_up" INTEGER NOT NULL,
    "data" BLOB NOT NULL,
    "sender_key" BLOB,
    "sender_data_type" INTEGER,

    PRIMARY KEY (room_id, session_id)
);
INSERT INTO "new_inbound_group_session"
    ("session_id", "room_id", "backed_up", "data", "sender_key", "sender_data_type")
    SELECT "session_id", "room_id", "backed_up", "data", "sender_key", "sender_data_type"
    FROM "inbound_group_session";
DROP TABLE "inbound_group_session";
ALTER TABLE "new_inbound_group_session" RENAME TO "inbound_group_session";
CREATE INDEX "inbound_group_session_sender_key_sender_data_type_idx"
    ON "inbound_group_session" ("sender_key", "sender_data_type", "session_id");

CREATE TABLE "new_direct_withheld_info" (
    "session_id" BLOB NOT NULL,
    "room_id" BLOB NOT NULL,
    "data" BLOB NOT NULL,

    PRIMARY KEY (room_id, session_id)
);
INSERT INTO "new_direct_withheld_info" ("session_id", "room_id", "data")
    SELECT "session_id", "room_id", "data" FROM "direct_withheld_info";
DROP TABLE "direct_withheld_info";
ALTER TABLE "new_direct_withheld_info" RENAME TO "direct_withheld_info";
