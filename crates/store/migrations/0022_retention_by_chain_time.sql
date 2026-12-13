-- A retention policy counts from the wall clock, and the API windows from the chain time of a
-- job's checkpoint. While ingest stops, the policies would drop rows that the windows still
-- serve. They stay, for the age that each holds, and no longer run on their schedule. The job of
-- each table drops its chunks after each commit, by the chain time of the commit.
SELECT alter_job(job_id, scheduled => false)
FROM timescaledb_information.jobs
WHERE proc_name = 'policy_retention'
    AND hypertable_name IN ('subnet_price', 'epoch_dividend', 'subnet_epoch', 'basket_snapshot');
