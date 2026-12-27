-- 100% synthetic negative fixture proving VartaMigrate fails closed on unsupported PG16 features.
CREATE TABLE unsupported_features_sample (
    id BIGINT PRIMARY KEY,
    tags TEXT[],
    search_vec TSVECTOR,
    net_addr INET,
    area_box BOX
);

CREATE INDEX idx_unsupported_tags_gin ON unsupported_features_sample USING gin (tags);
