# frozen_string_literal: true

require "json"
require "minitest/autorun"
require "socket"
require "vartadb"

class VartaClientRubyTest < Minitest::Test
  def setup
    @seen_db = nil
    @server = TCPServer.new("127.0.0.1", 0)
    @running = true
    @thread = Thread.new do
      while @running
        begin
          sock = @server.accept
        rescue IOError, Errno::EBADF
          break
        end
        begin
          request_line = sock.gets
          next unless request_line

          method, path_with_q, = request_line.split(" ", 3)
          path = path_with_q.to_s.split("?", 2).first
          headers = {}
          while (line = sock.gets)
            break if line == "\r\n" || line == "\n"

            k, v = line.split(":", 2)
            headers[k.downcase.strip] = v.to_s.strip if k && v
          end
          len = headers["content-length"].to_i
          sock.read(len) if len > 0
          @seen_db = headers["x-varta-database"] if headers["x-varta-database"]

          status = 200
          body = nil
          case [method, path]
          when ["GET", "/v1/health"]
            body = JSON.generate(status: "ok", version: "0.1.0-alpha")
          when ["GET", "/v1/ready"]
            sleep 0.15
            body = JSON.generate(status: "ok", version: "0.1.0-alpha")
          when ["POST", "/v1/auth/login"]
            body = JSON.generate(token: "ruby-tok", username: "admin")
          when ["POST", "/v1/query"], ["POST", "/v1/transactions/tx-rb-1/query"]
            body = JSON.generate(kind: "rows", rows: [{ "_id" => "u1", "age" => 25 }], total_rows: 1)
          when ["POST", "/v1/transactions"]
            body = JSON.generate(transaction_id: "tx-rb-1")
          when ["POST", "/v1/transactions/tx-rb-1/commit"]
            body = JSON.generate(commit_seq: 66)
          when ["GET", "/v1/databases"]
            body = JSON.generate(databases: [{ name: "default", is_default: true, ready: true }])
          when ["GET", "/v1/cdc"]
            body = JSON.generate(events: [], latest_seq: 66)
          when ["POST", "/v1/auth/logout"]
            status = 204
          else
            status = 403
            body = JSON.generate(code: "FORBIDDEN", message: "denied", request_id: "req-rb")
          end

          if status == 204
            sock.write("HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
          else
            sock.write("HTTP/1.1 #{status} OK\r\nContent-Type: application/json\r\nContent-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}")
          end
        ensure
          sock.close rescue nil
        end
      end
    end
    @base_url = "http://127.0.0.1:#{@server.addr[1]}"
  end

  def teardown
    @running = false
    @server.close rescue nil
    @thread.join(2)
  end

  def test_non_loopback_plaintext_rejected
    err = assert_raises(VartaDB::Error) { VartaDB::Client.new("http://db.example.com:7443") }
    assert_equal "08001", err.code
  end

  def test_positive_and_negative_flows
    client = VartaDB::Client.new(@base_url, timeout_seconds: 5.0, database: "analytics")

    err_unauth = assert_raises(VartaDB::Error) { client.query("users.take(1)") }
    assert_equal "UNAUTHENTICATED", err_unauth.code

    assert_equal "ok", client.health["status"]
    client.login("admin", "pw")

    res = client.query("SELECT * FROM users WHERE age >= $1", { "$1" => 20 }, "sql")
    assert_equal 1, res["total_rows"]
    assert_equal "analytics", @seen_db

    err_lang = assert_raises(VartaDB::Error) { client.query("x", {}, "cypher") }
    assert_equal "INVALID_QUERY", err_lang.code

    tx = client.begin_transaction
    assert_equal "tx-rb-1", tx.transaction_id
    assert_equal 66, tx.commit("req-rb-1")

    assert_equal 1, client.list_databases.length
    assert_equal 66, client.cdc_since(after_seq: 0, limit: 10)["latest_seq"]

    err_forbidden = assert_raises(VartaDB::Error) { client.create_database("denied_db") }
    assert_equal "FORBIDDEN", err_forbidden.code
    assert_equal "req-rb", err_forbidden.request_id

    client.logout
    assert_nil client.token
  end

  def test_timeout_mapped_to_deadline_exceeded
    client = VartaDB::Client.new(@base_url, timeout_seconds: 0.04)
    err = assert_raises(VartaDB::Error) { client.ready }
    assert_equal "DEADLINE_EXCEEDED", err.code
  end
end
