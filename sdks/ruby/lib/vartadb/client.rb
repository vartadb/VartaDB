# frozen_string_literal: true

require "json"
require "net/http"
require "openssl"
require "uri"

module VartaDB
  # TLS-1.3-first synchronous Ruby connector for VartaDB `/v1` HTTP JSON API.
  class Client
    attr_reader :base_url, :token
    attr_accessor :database

    def initialize(base_url, ca_cert_path: nil, timeout_seconds: 30.0, database: nil)
      trimmed = base_url.to_s.strip.sub(%r{/+\z}, "")
      raise Error.new("INVALID_QUERY", "base_url must not be empty") if trimmed.empty?

      @uri = URI.parse(trimmed)
      if @uri.scheme == "http" && !loopback?(@uri.host)
        raise Error.new("08001", "plaintext http prohibited for non-loopback host '#{@uri.host}'")
      end
      raise Error.new("INVALID_QUERY", "unsupported scheme '#{@uri.scheme}'") unless %w[https http].include?(@uri.scheme)

      @base_url = trimmed
      @ca_cert_path = ca_cert_path
      @timeout_seconds = timeout_seconds.to_f
      @token = nil
      @database = database
    end

    def health
      request_json("GET", "/v1/health", nil, false)
    end

    def ready
      request_json("GET", "/v1/ready", nil, false)
    end

    def metrics
      request_raw("GET", "/v1/metrics", nil, false)
    end

    def capabilities
      request_json("GET", "/v1/capabilities", nil, false)
    end

    def login(username, password)
      resp = request_json("POST", "/v1/auth/login", { username: username, password: password }, false)
      tok = resp["token"]
      raise Error.new("INTERNAL", "login response missing token") if tok.nil? || tok.empty?

      @token = tok
      resp
    end

    def logout
      request_raw("POST", "/v1/auth/logout", nil, true)
      @token = nil
      nil
    end

    def query(statement, params = {}, language = "vartaql")
      lang = validate_language(language)
      request_json("POST", "/v1/query", { vql: statement, params: params || {}, language: lang }, true)
    end

    def begin_transaction
      resp = request_json("POST", "/v1/transactions", nil, true)
      Transaction.new(self, resp.fetch("transaction_id"))
    end

    def txn_query(txn_id, statement, params = {}, language = "vartaql")
      lang = validate_language(language)
      path = "/v1/transactions/#{URI.encode_www_form_component(txn_id)}/query"
      request_json("POST", path, { vql: statement, params: params || {}, language: lang }, true)
    end

    def commit_transaction(txn_id, request_id = nil)
      path = "/v1/transactions/#{URI.encode_www_form_component(txn_id)}/commit"
      body = request_id ? { request_id: request_id } : {}
      resp = request_json("POST", path, body, true)
      resp.fetch("commit_seq").to_i
    end

    def rollback_transaction(txn_id)
      path = "/v1/transactions/#{URI.encode_www_form_component(txn_id)}/rollback"
      request_raw("POST", path, nil, true)
      nil
    end

    def lookup_request_id(request_id)
      path = "/v1/idempotency/#{URI.encode_www_form_component(request_id)}"
      resp = request_json("GET", path, nil, true)
      val = resp["commit_seq"]
      val.nil? ? nil : val.to_i
    end

    def cdc_since(after_seq: 0, limit: 100)
      request_json("GET", "/v1/cdc?after_seq=#{after_seq.to_i}&limit=#{limit.to_i}", nil, true)
    end

    def list_databases
      resp = request_json("GET", "/v1/databases", nil, true)
      resp.fetch("databases", [])
    end

    def create_database(name)
      request_json("POST", "/v1/databases", { name: name }, true)
    end

    def delete_database(name)
      request_raw("DELETE", "/v1/databases/#{URI.encode_www_form_component(name)}", nil, true)
      nil
    end

    private

    def loopback?(host)
      %w[127.0.0.1 localhost ::1].include?(host.to_s.downcase)
    end

    def validate_language(language)
      lang = language.to_s
      raise Error.new("INVALID_QUERY", "unsupported language '#{lang}'") unless %w[vartaql sql].include?(lang)

      lang
    end

    def request_json(method, path, body, auth)
      raw = request_raw(method, path, body, auth)
      return {} if raw.nil? || raw.empty?

      JSON.parse(raw)
    rescue JSON::ParserError => e
      raise Error.new("INTERNAL", "invalid JSON response: #{e.message}")
    end

    def request_raw(method, path, body, auth)
      uri = URI.parse("#{@base_url}#{path}")
      http = Net::HTTP.new(uri.host, uri.port)
      http.open_timeout = @timeout_seconds
      http.read_timeout = @timeout_seconds
      if uri.scheme == "https"
        http.use_ssl = true
        http.verify_mode = OpenSSL::SSL::VERIFY_PEER
        http.ca_file = @ca_cert_path if @ca_cert_path && !@ca_cert_path.empty?
        http.ssl_version = :TLSv1_3 if defined?(OpenSSL::SSL::TLS1_3_VERSION)
      end

      req_class = case method
                  when "GET" then Net::HTTP::Get
                  when "POST" then Net::HTTP::Post
                  when "DELETE" then Net::HTTP::Delete
                  else raise Error.new("INVALID_QUERY", "unsupported HTTP method #{method}")
                  end

      req = req_class.new(uri.request_uri)
      req["Accept"] = "application/json"
      if auth
        raise Error.new("UNAUTHENTICATED", "client is not logged in") if @token.nil? || @token.empty?

        req["Authorization"] = "Bearer #{@token}"
      end
      if @database && !@database.to_s.strip.empty? && @database.to_s.strip != "default"
        req["X-Varta-Database"] = @database.to_s.strip
      end
      if body
        req["Content-Type"] = "application/json"
        req.body = JSON.generate(body)
      end

      resp = http.request(req)
      code = resp.code.to_i
      raw = resp.body.to_s
      if code < 200 || code >= 300
        begin
          parsed = JSON.parse(raw)
          raise Error.new(parsed.fetch("code", "INTERNAL"), parsed.fetch("message", raw), parsed.fetch("request_id", ""), code)
        rescue JSON::ParserError
          raise Error.new("INTERNAL", raw, "", code)
        end
      end
      raw
    rescue Net::ReadTimeout, Net::OpenTimeout, Timeout::Error => e
      raise Error.new("DEADLINE_EXCEEDED", "request timed out: #{e.message}")
    rescue OpenSSL::SSL::SSLError => e
      raise Error.new("STORAGE_ERROR", "TLS error: #{e.message}")
    rescue SystemCallError, SocketError => e
      raise Error.new("STORAGE_ERROR", "transport error: #{e.message}")
    end
  end
end
