# frozen_string_literal: true

module VartaDB
  # Scoped server-side MVCC transaction handle.
  class Transaction
    attr_reader :transaction_id

    def initialize(client, transaction_id)
      @client = client
      @transaction_id = transaction_id
      @closed = false
    end

    def query(statement, params = {}, language = "vartaql")
      @client.txn_query(@transaction_id, statement, params, language)
    end

    def commit(request_id = nil)
      seq = @client.commit_transaction(@transaction_id, request_id)
      @closed = true
      seq
    end

    def rollback
      return if @closed

      @client.rollback_transaction(@transaction_id)
      @closed = true
    end

    def closed?
      @closed
    end
  end
end
