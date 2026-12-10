# frozen_string_literal: true

module VartaDB
  # Structured error raised on VartaDB API or transport failures.
  class Error < StandardError
    attr_reader :code, :request_id, :http_status

    def initialize(code, message, request_id = "", http_status = 0)
      @code = code.to_s
      @request_id = request_id.to_s
      @http_status = http_status.to_i
      formatted = @request_id.empty? ? "VartaError(#{@code}): #{message}" : "VartaError(#{@code}): #{message} (req=#{@request_id})"
      super(formatted)
    end
  end
end
