-- Rebuild the table to remove the value length check on existing libraries.
CREATE TABLE plugin_state_new (
    instance_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE CHECK (instance_id <> 'local'),
    key TEXT NOT NULL,
    value BLOB NOT NULL,
    PRIMARY KEY (instance_id, key)
);

INSERT INTO plugin_state_new (instance_id, key, value)
SELECT instance_id, key, value FROM plugin_state;
DROP TABLE plugin_state;
ALTER TABLE plugin_state_new RENAME TO plugin_state;
