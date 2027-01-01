use super::*;

#[test]
fn claims_once_rechecks_permissions_and_isolates_history() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE users(id INTEGER PRIMARY KEY, role TEXT); CREATE TABLE roles(name TEXT PRIMARY KEY, permissions_json TEXT); INSERT INTO users VALUES (1,'admin'),(2,'custom'); INSERT INTO roles VALUES ('custom','[\"backups.manage\"]');
        CREATE TABLE backup_jobs(id INTEGER PRIMARY KEY,kind TEXT,target_id TEXT,name TEXT,filename TEXT,size_bytes INTEGER,status TEXT,created_at INTEGER,finished_at INTEGER,note TEXT); INSERT INTO backup_jobs VALUES(5,'system','','nightly','a.tar.gz',12,'completed',1,1,'');").unwrap();
    db.execute_batch(include_str!("../drills.sql")).unwrap();
    assert!(save_period(&db, 1, 5, -1, 0).is_err());
    save_period(&db, 1, 5, 1, 0).unwrap();
    save_period(&db, 2, 5, 1, 1).unwrap();
    assert!(claim(&mut db, 86399).unwrap().is_none());
    let (owner, job) = claim(&mut db, 86400).unwrap().unwrap();
    assert_eq!(owner, 1);
    assert!(claim(&mut db, 86400).unwrap().is_none());
    let mut report = Report::new(&job, true);
    report.failure = Some("归档缺失".into());
    store(&mut db, owner, &mut report).unwrap();
    assert_eq!(
        get_report(&db, 1, report.id).unwrap().failure,
        report.failure
    );
    assert!(get_report(&db, 2, report.id).is_err());
    assert!(read_history(&db, 2).unwrap().items.is_empty());
    db.execute("UPDATE roles SET permissions_json='[]'", [])
        .unwrap();
    assert!(claim(&mut db, 86401).unwrap().is_none());
    assert!(read_history(&db, 2).unwrap().schedules.is_empty());
    assert_eq!(read_history(&db, 1).unwrap().schedules[0].next_at, 172800);
    db.execute("DELETE FROM backup_jobs", []).unwrap();
    assert!(read_history(&db, 1).unwrap().schedules.is_empty());
    assert_eq!(get_report(&db, 1, report.id).unwrap().job_id, 5);
}

#[test]
fn scheduled_drill_follows_newest_completed_archive_of_same_kind() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE users(id INTEGER PRIMARY KEY, role TEXT); CREATE TABLE roles(name TEXT PRIMARY KEY, permissions_json TEXT); INSERT INTO users VALUES (1,'admin');
        CREATE TABLE backup_jobs(id INTEGER PRIMARY KEY,kind TEXT,target_id TEXT,name TEXT,filename TEXT,size_bytes INTEGER,status TEXT,created_at INTEGER,finished_at INTEGER,note TEXT);
        INSERT INTO backup_jobs VALUES(5,'system','','old','a.tar.gz',12,'completed',10,10,''),(8,'system','','new','b.tar.gz',12,'completed',20,20,''),(9,'website','','site','c.tar.gz',12,'completed',30,30,'');").unwrap();
    db.execute_batch(include_str!("../drills.sql")).unwrap();
    save_period(&db, 1, 5, 1, 0).unwrap();
    let (owner, job) = claim(&mut db, 86_400).unwrap().unwrap();
    assert_eq!(owner, 1);
    assert_eq!(job.id, 8);
    assert_eq!(read_history(&db, 1).unwrap().schedules[0].job_id, 8);
}
