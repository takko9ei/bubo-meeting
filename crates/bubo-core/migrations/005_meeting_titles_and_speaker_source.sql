ALTER TABLE meetings ADD COLUMN title_source TEXT NOT NULL DEFAULT 'manual'
    CHECK (title_source IN ('auto', 'manual'));

UPDATE meetings
SET title = strftime('%Y-%m-%d %H:%M', created_at_ms / 1000, 'unixepoch', 'localtime') || ' 会议',
    title_source = 'auto'
WHERE lower(trim(title, ' ' || char(9, 10, 13, 12288))) IN (
    '', '未命名', '未命名会议', '未命名的会议', '无标题', '无标题会议', '新建会议',
    'untitled', 'untitled meeting', 'new meeting'
)
AND strftime('%Y-%m-%d %H:%M', created_at_ms / 1000, 'unixepoch', 'localtime') IS NOT NULL;

ALTER TABLE participants ADD COLUMN source TEXT NOT NULL DEFAULT 'manual'
    CHECK (source IN ('auto', 'manual'));
