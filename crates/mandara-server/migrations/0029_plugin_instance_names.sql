-- Keep legacy IDs as display names. Allocate each replacement UUID once,
-- including for disabled instances and components missing from disk.
ALTER TABLE plugin_instances ADD COLUMN name TEXT NOT NULL DEFAULT '';
CREATE TEMP TABLE instance_ids (old_id TEXT PRIMARY KEY NOT NULL, new_id TEXT UNIQUE NOT NULL);
INSERT INTO instance_ids
SELECT id, lower(hex(randomblob(6)) || '4' || substr(hex(randomblob(2)), 2) ||
                 substr('89ab', 1 + (random() & 3), 1) || substr(hex(randomblob(8)), 2))
FROM plugin_instances;

-- Insert the new parents before moving state: deleting the old parents first
-- would cascade into plugin_state, which has no ON UPDATE action.
INSERT INTO plugin_instances (id, name, wasm_file, config, enabled, created_at)
SELECT new_id, old_id, wasm_file, config, enabled, created_at
FROM plugin_instances JOIN instance_ids ON id = old_id;
UPDATE plugin_state SET instance_id = new_id FROM instance_ids WHERE instance_id = old_id;
UPDATE books SET meta_source = new_id FROM instance_ids WHERE meta_source = old_id;
UPDATE series SET meta_source = new_id FROM instance_ids WHERE meta_source = old_id;
-- Empty plugin labels follow future renames; preserve user-edited labels.
-- Local uploads use their own file ID as external_id, even if an old plugin
-- was also named 'local'. Never reclassify a private upload.
UPDATE book_files SET source = new_id,
    label = CASE WHEN label IN (old_id || ' 虚拟', old_id || ' 下载') THEN '' ELSE label END
FROM instance_ids WHERE source = old_id AND
    (source <> 'local' OR (visibility = 'public' AND external_id <> id));
DELETE FROM plugin_instances WHERE id IN (SELECT old_id FROM instance_ids);
DROP TABLE instance_ids;
