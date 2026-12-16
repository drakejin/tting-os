-- 이 데이터 폴더의 고정 id. 처음 만들 때 한 번 정하고 바꾸지 않는다. 데이터 옮기기(`get_data_schema` 의 `instance`)가
-- 같은 주소에 뜬 다른 데이터 폴더를 가리는 데 쓴다. 옮기는 표가 아니다(폴더마다 자기 것을 둔다).
CREATE TABLE instance (
  id         TEXT PRIMARY KEY,
  created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
) STRICT;
INSERT INTO instance (id) VALUES (lower(hex(randomblob(16))));
