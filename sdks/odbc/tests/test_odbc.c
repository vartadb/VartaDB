#include <sql.h>
#include <sqlext.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(rc, msg) do { \
    if ((rc) != SQL_SUCCESS && (rc) != SQL_SUCCESS_WITH_INFO) { \
        fprintf(stderr, "FAIL: %s (rc=%d)\n", (msg), (int)(rc)); \
        return 1; \
    } \
} while (0)

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "Usage: %s <port>\n", argv[0]);
        return 2;
    }
    const char *port = argv[1];

    SQLHENV env = SQL_NULL_HANDLE;
    SQLHDBC dbc = SQL_NULL_HANDLE;
    SQLHSTMT stmt = SQL_NULL_HANDLE;

    CHECK(SQLAllocHandle(SQL_HANDLE_ENV, SQL_NULL_HANDLE, &env), "alloc env");
    CHECK(SQLSetEnvAttr(env, SQL_ATTR_ODBC_VERSION, (SQLPOINTER)SQL_OV_ODBC3, 0), "set odbc3");
    CHECK(SQLAllocHandle(SQL_HANDLE_DBC, env, &dbc), "alloc dbc");

    /* Negative: non-loopback plaintext http must be rejected. */
    SQLRETURN rc_plain = SQLDriverConnect(
        dbc, NULL,
        (SQLCHAR *)"Server=http://db.example.com:7443;UID=admin;PWD=pw;",
        SQL_NTS, NULL, 0, NULL, SQL_DRIVER_NOPROMPT);
    if (rc_plain != SQL_ERROR) {
        fprintf(stderr, "FAIL: expected non-loopback http rejection\n");
        return 1;
    }
    SQLCHAR state[6] = {0};
    SQLINTEGER nat = 0;
    SQLCHAR msg[256] = {0};
    SQLSMALLINT mlen = 0;
    CHECK(SQLGetDiagRec(SQL_HANDLE_DBC, dbc, 1, state, &nat, msg, sizeof(msg), &mlen), "diag plain");
    if (strcmp((char *)state, "08001") != 0) {
        fprintf(stderr, "FAIL: expected 08001, got %s\n", state);
        return 1;
    }

    char conn_str[256];
    snprintf(conn_str, sizeof(conn_str),
             "Server=http://127.0.0.1:%s;Database=sales;UID=admin;PWD=secret;Language=sql;", port);
    CHECK(SQLDriverConnect(dbc, NULL, (SQLCHAR *)conn_str, SQL_NTS, NULL, 0, NULL, SQL_DRIVER_NOPROMPT), "connect");

    char dbms[64] = {0};
    SQLSMALLINT dlen = 0;
    CHECK(SQLGetInfo(dbc, SQL_DBMS_NAME, dbms, sizeof(dbms), &dlen), "get dbms name");
    if (strcmp(dbms, "VartaDB") != 0) {
        fprintf(stderr, "FAIL: unexpected DBMS name %s\n", dbms);
        return 1;
    }

    CHECK(SQLAllocHandle(SQL_HANDLE_STMT, dbc, &stmt), "alloc stmt");

    /* SELECT rows + NULL check */
    CHECK(SQLExecDirect(stmt, (SQLCHAR *)"SELECT _id, age FROM users", SQL_NTS), "select");
    SQLSMALLINT ncols = 0;
    CHECK(SQLNumResultCols(stmt, &ncols), "num cols");
    if (ncols != 2) {
        fprintf(stderr, "FAIL: expected 2 cols, got %d\n", ncols);
        return 1;
    }

    CHECK(SQLFetch(stmt), "fetch row 1");
    char id_buf[64] = {0};
    SQLINTEGER age = 0;
    SQLLEN ind_id = 0, ind_age = 0;
    CHECK(SQLGetData(stmt, 1, SQL_C_CHAR, id_buf, sizeof(id_buf), &ind_id), "get col 1");
    CHECK(SQLGetData(stmt, 2, SQL_C_SLONG, &age, sizeof(age), &ind_age), "get col 2");
    if (strcmp(id_buf, "u1") != 0 || age != 33) {
        fprintf(stderr, "FAIL: row 1 mismatch (%s, %d)\n", id_buf, (int)age);
        return 1;
    }

    CHECK(SQLFetch(stmt), "fetch row 2");
    CHECK(SQLGetData(stmt, 2, SQL_C_SLONG, &age, sizeof(age), &ind_age), "get row 2 null age");
    if (ind_age != SQL_NULL_DATA) {
        fprintf(stderr, "FAIL: expected SQL_NULL_DATA\n");
        return 1;
    }
    if (SQLFetch(stmt) != SQL_NO_DATA) {
        fprintf(stderr, "FAIL: expected SQL_NO_DATA\n");
        return 1;
    }
    CHECK(SQLCloseCursor(stmt), "close cursor");

    /* Transaction + INSERT affected rows */
    CHECK(SQLSetConnectAttr(dbc, SQL_ATTR_AUTOCOMMIT, (SQLPOINTER)SQL_AUTOCOMMIT_OFF, 0), "autocommit off");
    CHECK(SQLExecDirect(stmt, (SQLCHAR *)"INSERT INTO users (_id) VALUES ('u3')", SQL_NTS), "insert");
    SQLLEN affected = 0;
    CHECK(SQLRowCount(stmt, &affected), "row count");
    if (affected != 3) {
        fprintf(stderr, "FAIL: expected affected=3, got %ld\n", (long)affected);
        return 1;
    }
    CHECK(SQLEndTran(SQL_HANDLE_DBC, dbc, SQL_COMMIT), "commit tran");

    CHECK(SQLFreeHandle(SQL_HANDLE_STMT, stmt), "free stmt");
    CHECK(SQLDisconnect(dbc), "disconnect");
    CHECK(SQLFreeHandle(SQL_HANDLE_DBC, dbc), "free dbc");
    CHECK(SQLFreeHandle(SQL_HANDLE_ENV, env), "free env");

    printf("VartaDB ODBC C11 tests: ALL PASS\n");
    return 0;
}
