-- The decision that asked again when an approved run found its approval no longer held: the
-- one that replaced it, so whoever follows the first one can follow on to its successor
ALTER TABLE decisions ADD COLUMN replaced_by TEXT;
