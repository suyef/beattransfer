-- A session with 20 finished transfers, 3 destination parts each: what /api/state returns for a returning user.
INSERT INTO sessions VALUES ('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa');
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<20)
INSERT INTO jobs (id,session,source,name,snapshot,status,stage,loaded,total,cursor,added,created)
SELECT 'job'||i,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','src'||i,'Mix '||i,'s','complete','write',500,500,500,500,i FROM n;
INSERT INTO parts (job,num,playlist,amount) SELECT id,k,'PL'||id||k,200 FROM jobs, (SELECT 1 k UNION SELECT 2 UNION SELECT 3);
