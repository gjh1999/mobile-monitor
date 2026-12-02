ALTER TABLE diagnostic_samples ADD COLUMN charge_bytes bigint NOT NULL DEFAULT 512;

UPDATE workspaces w
   SET used_bytes = w.used_bytes + samples.total
  FROM (SELECT workspace_id, SUM(charge_bytes) AS total
          FROM diagnostic_samples GROUP BY workspace_id) samples
 WHERE w.workspace_id = samples.workspace_id;

CREATE FUNCTION account_diagnostic_sample() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        UPDATE workspaces SET used_bytes = used_bytes + NEW.charge_bytes
         WHERE workspace_id = NEW.workspace_id AND quota_bytes - used_bytes >= NEW.charge_bytes;
        IF NOT FOUND THEN
            RETURN NULL;
        END IF;
        RETURN NEW;
    END IF;
    UPDATE workspaces SET used_bytes = used_bytes - OLD.charge_bytes
     WHERE workspace_id = OLD.workspace_id;
    RETURN OLD;
END;
$$;

CREATE TRIGGER diagnostic_sample_quota_insert
    BEFORE INSERT ON diagnostic_samples FOR EACH ROW EXECUTE FUNCTION account_diagnostic_sample();
CREATE TRIGGER diagnostic_sample_quota_delete
    AFTER DELETE ON diagnostic_samples FOR EACH ROW EXECUTE FUNCTION account_diagnostic_sample();
