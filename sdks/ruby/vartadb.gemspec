Gem::Specification.new do |spec|
  spec.name          = "vartadb"
  spec.version       = "0.1.0.alpha"
  spec.authors       = ["VartaDB"]
  spec.summary       = "TLS-1.3-first Ruby connector for VartaDB /v1 HTTP JSON API"
  spec.license       = "Apache-2.0"
  spec.required_ruby_version = ">= 2.6.0"
  spec.files         = Dir["lib/**/*.rb", "README.md"]
  spec.require_paths = ["lib"]
end
