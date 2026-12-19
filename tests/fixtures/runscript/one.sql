-- comment line
CREATE TABLE T(ID INT, B BINARY(3), C CLOB);
-- x
INSERT INTO T VALUES(1, X'0a0b0c', 'x');
-- only comment
