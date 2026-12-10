SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=?1 COLLATE NOCASE AND type='table' AND wr=0)
             AND EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2 COLLATE NOCASE AND upper(type)='INTEGER' AND pk=1)
             AND NOT EXISTS(SELECT 1 FROM pragma_index_list(?1) WHERE origin='pk')