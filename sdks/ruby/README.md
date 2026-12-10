# VartaDB Ruby SDK (`sdks/ruby`)

Zero-dependency TLS-1.3-first Ruby connector (`>= 2.6`) for VartaDB `/v1`.

## Quick Usage

```ruby
require "vartadb"

client = VartaDB::Client.new("https://127.0.0.1:7443", ca_cert_path: "/path/to/server.crt", database: "default")
client.login("admin", "secret")
res = client.query("SELECT _id, name FROM users WHERE age >= $1", { "$1" => 21 }, "sql")
client.logout
```

## Run Tests

```sh
ruby -I sdks/ruby/lib sdks/ruby/test/test_client.rb
```
