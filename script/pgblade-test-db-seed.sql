-- Deterministic seed data for the PgBlade local test database.
-- Idempotent: drops everything it creates first. Run via script/pgblade-test-db seed.

\set ON_ERROR_STOP on

-- ---------------------------------------------------------------------------
-- Cleanup
-- ---------------------------------------------------------------------------
DROP DATABASE IF EXISTS pgblade_test_2;
DROP SCHEMA IF EXISTS sales CASCADE;
DROP SCHEMA IF EXISTS inventory CASCADE;
DROP SCHEMA IF EXISTS audit CASCADE;
DROP TABLE IF EXISTS public.big_table, public.wide_table, public.no_pk_log,
	public.long_text, public.users CASCADE;
DROP SEQUENCE IF EXISTS public.invoice_number_seq;
DROP FUNCTION IF EXISTS public.touch_updated_at() CASCADE;
DROP FUNCTION IF EXISTS public.log_product_change() CASCADE;
DROP FUNCTION IF EXISTS public.next_invoice_number();
DROP FUNCTION IF EXISTS public.user_display_name(bigint);

SELECT setseed(0.42);

CREATE SCHEMA sales;
CREATE SCHEMA inventory;
CREATE SCHEMA audit;

CREATE TYPE sales.order_status AS ENUM ('pending', 'paid', 'shipped', 'cancelled');

-- ---------------------------------------------------------------------------
-- public.users
-- ---------------------------------------------------------------------------
CREATE TABLE public.users (
	id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
	email text UNIQUE NOT NULL,
	full_name varchar(120),
	password_hash text,
	phone text,
	is_active boolean NOT NULL DEFAULT true,
	balance numeric(12, 2),
	born_on date,
	created_at timestamptz NOT NULL DEFAULT now(),
	last_login inet,
	tags text[],
	settings jsonb,
	avatar bytea
);

INSERT INTO public.users (
	email, full_name, password_hash, phone, is_active, balance, born_on,
	created_at, last_login, tags, settings, avatar
)
SELECT
	'user' || i || '@example.com',
	CASE WHEN i % 17 = 0 THEN NULL ELSE 'User Number ' || i END,
	CASE WHEN i % 13 = 0 THEN NULL ELSE md5('password' || i) END,
	CASE WHEN i % 11 = 0 THEN NULL ELSE '+49 69 ' || lpad((i * 7919 % 10000000)::text, 7, '0') END,
	i % 9 <> 0,
	CASE WHEN i % 7 = 0 THEN NULL ELSE round((random() * 20000 - 2000)::numeric, 2) END,
	CASE WHEN i % 19 = 0 THEN NULL ELSE date '1960-01-01' + (random() * 15000)::int END,
	timestamptz '2025-01-01 00:00:00+00' + random() * interval '365 days',
	CASE WHEN i % 5 = 0 THEN NULL ELSE ('10.' || (i % 250) || '.' || (i % 100) || '.' || (i % 200 + 1))::inet END,
	CASE WHEN i % 6 = 0 THEN NULL ELSE ARRAY['tag' || (i % 10), 'group' || (i % 4)] END,
	CASE WHEN i % 8 = 0 THEN NULL
		ELSE jsonb_build_object('theme', CASE WHEN i % 2 = 0 THEN 'dark' ELSE 'light' END,
			'notifications', i % 3 = 0, 'level', i % 50) END,
	CASE WHEN i % 23 = 0 THEN NULL ELSE decode(md5(i::text), 'hex') END
FROM generate_series(1, 1000) AS i;

UPDATE public.users SET full_name = 'Zoë Müller 🚀' WHERE id = 101;
UPDATE public.users SET full_name = 'José Ñúñez' WHERE id = 102;
UPDATE public.users SET full_name = '李小龍' WHERE id = 103;
UPDATE public.users SET full_name = 'Ольга Иванова' WHERE id = 104;
UPDATE public.users SET full_name = 'O''Brien; DROP TABLE users;--' WHERE id = 105;

UPDATE public.users
SET settings = jsonb_build_object(
	'profile', jsonb_build_object(
		'name', 'Large Doc ' || id,
		'history', (
			SELECT jsonb_agg(jsonb_build_object(
				'step', s,
				'label', 'step-' || s,
				'meta', jsonb_build_object('nested', jsonb_build_object('deeper', jsonb_build_array(s, s * 2, s * 3)))
			))
			FROM generate_series(1, 400) AS s
		)
	),
	'preferences', jsonb_build_object(
		'locales', jsonb_build_array('en', 'de', 'fr', 'ja'),
		'matrix', (SELECT jsonb_agg(jsonb_build_array(1, 2, 3, 4, 5)) FROM generate_series(1, 100))
	)
)
WHERE id IN (1, 2, 3);

-- ---------------------------------------------------------------------------
-- inventory.products
-- ---------------------------------------------------------------------------
CREATE TABLE inventory.products (
	id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
	sku text UNIQUE NOT NULL,
	name text NOT NULL,
	price numeric(10, 2) NOT NULL,
	stock integer NOT NULL DEFAULT 0,
	attributes jsonb,
	discontinued boolean NOT NULL DEFAULT false
);

INSERT INTO inventory.products (sku, name, price, stock, attributes, discontinued)
SELECT
	'SKU-' || lpad(i::text, 5, '0'),
	'Product ' || i,
	round((random() * 500 + 1)::numeric, 2),
	(random() * 1000)::int,
	jsonb_build_object('color', (ARRAY['red', 'green', 'blue', 'black'])[1 + i % 4],
		'weight_kg', round((random() * 20)::numeric, 2),
		'tags', jsonb_build_array('t' || i % 5, 't' || i % 7)),
	i % 10 = 0
FROM generate_series(1, 300) AS i;

CREATE INDEX products_attributes_gin ON inventory.products USING gin (attributes);
CREATE INDEX products_stock_active_idx ON inventory.products (stock) WHERE NOT discontinued;

-- ---------------------------------------------------------------------------
-- sales.orders / sales.order_items
-- ---------------------------------------------------------------------------
CREATE TABLE sales.orders (
	id serial PRIMARY KEY,
	user_id bigint NOT NULL REFERENCES public.users (id) ON DELETE CASCADE,
	status sales.order_status NOT NULL DEFAULT 'pending',
	total numeric(12, 2) NOT NULL,
	ordered_at timestamptz NOT NULL,
	note text,
	updated_at timestamptz
);

INSERT INTO sales.orders (user_id, status, total, ordered_at, note)
SELECT
	1 + (random() * 999)::int,
	(ARRAY['pending', 'paid', 'shipped', 'cancelled'])[1 + (random() * 3)::int]::sales.order_status,
	round((random() * 900 + 5)::numeric, 2),
	timestamptz '2025-06-01 00:00:00+00' + random() * interval '500 days',
	CASE WHEN i % 4 = 0 THEN 'Order note ' || i ELSE NULL END
FROM generate_series(1, 5000) AS i;

CREATE INDEX orders_user_id_idx ON sales.orders (user_id);
CREATE INDEX orders_ordered_at_idx ON sales.orders (ordered_at);

CREATE TEMP TABLE numbered_products AS
SELECT id, row_number() OVER (ORDER BY sku) AS n FROM inventory.products;

CREATE TABLE sales.order_items (
	order_id integer NOT NULL REFERENCES sales.orders (id) ON DELETE CASCADE,
	line_no integer NOT NULL,
	product_id uuid NOT NULL REFERENCES inventory.products (id),
	quantity integer NOT NULL,
	unit_price numeric(10, 2) NOT NULL,
	PRIMARY KEY (order_id, line_no)
);

INSERT INTO sales.order_items (order_id, line_no, product_id, quantity, unit_price)
SELECT
	o,
	l,
	(SELECT np.id FROM numbered_products np WHERE np.n = 1 + (o * 7 + l * 13) % 300),
	1 + (random() * 9)::int,
	round((random() * 400 + 1)::numeric, 2)
FROM generate_series(1, 5000) AS o, generate_series(1, 3) AS l;

DROP TABLE numbered_products;

-- ---------------------------------------------------------------------------
-- sales.events (partitioned)
-- ---------------------------------------------------------------------------
CREATE TABLE sales.events (
	id bigint GENERATED ALWAYS AS IDENTITY,
	occurred_at timestamptz NOT NULL,
	event_type text NOT NULL,
	payload jsonb,
	PRIMARY KEY (id, occurred_at)
) PARTITION BY RANGE (occurred_at);

CREATE TABLE sales.events_2026_01 PARTITION OF sales.events
	FOR VALUES FROM ('2026-01-01') TO ('2026-02-01');
CREATE TABLE sales.events_2026_02 PARTITION OF sales.events
	FOR VALUES FROM ('2026-02-01') TO ('2026-03-01');
CREATE TABLE sales.events_2026_03 PARTITION OF sales.events
	FOR VALUES FROM ('2026-03-01') TO ('2026-04-01');
CREATE TABLE sales.events_default PARTITION OF sales.events DEFAULT;

INSERT INTO sales.events (occurred_at, event_type, payload)
SELECT
	timestamptz '2026-01-01 00:00:00+00' + random() * interval '100 days',
	(ARRAY['click', 'view', 'purchase', 'login', 'logout'])[1 + i % 5],
	jsonb_build_object('session', md5(i::text), 'n', i)
FROM generate_series(1, 30000) AS i;

-- ---------------------------------------------------------------------------
-- public.big_table / wide_table / no_pk_log / long_text
-- ---------------------------------------------------------------------------
CREATE TABLE public.big_table (
	id bigint PRIMARY KEY,
	category text,
	value double precision,
	payload text,
	created_at timestamptz
);

INSERT INTO public.big_table
SELECT
	i,
	'category_' || (i % 25),
	random() * 10000,
	md5(i::text) || md5((i * 3)::text),
	timestamptz '2024-01-01 00:00:00+00' + (i || ' minutes')::interval
FROM generate_series(1, 200000) AS i;

CREATE TABLE public.wide_table (
	c01 integer PRIMARY KEY, c02 bigint, c03 smallint, c04 text, c05 varchar(50),
	c06 numeric(10, 2), c07 real, c08 double precision, c09 boolean, c10 date,
	c11 time, c12 timestamp, c13 timestamptz, c14 interval, c15 uuid,
	c16 jsonb, c17 json, c18 bytea, c19 inet, c20 cidr,
	c21 macaddr, c22 text[], c23 integer[], c24 numeric, c25 char(8),
	c26 money, c27 int4range, c28 tsrange, c29 point, c30 xml,
	c31 integer, c32 bigint, c33 text, c34 varchar(20), c35 numeric(5, 1),
	c36 boolean, c37 date, c38 timestamptz, c39 jsonb, c40 text
);

INSERT INTO public.wide_table
SELECT
	i, i::bigint * 1000000000, (i % 32000)::smallint, 'text ' || i, 'varchar ' || i,
	round((random() * 1000)::numeric, 2), random()::real, random(), i % 2 = 0, date '2026-01-01' + i,
	time '08:00' + (i || ' minutes')::interval, timestamp '2026-01-01 12:00' + (i || ' hours')::interval,
	timestamptz '2026-01-01 12:00+00' + (i || ' hours')::interval, (i || ' days')::interval,
	md5('wide' || i)::uuid,
	jsonb_build_object('i', i), json_build_object('i', i), decode(md5(i::text), 'hex'),
	('192.168.0.' || i)::inet, ('10.' || i || '.0.0/16')::cidr,
	('08:00:2b:01:02:' || lpad(to_hex(i), 2, '0'))::macaddr, ARRAY['a' || i, 'b' || i], ARRAY[i, i + 1, i + 2],
	i * 1.5, 'c' || i, (i * 10.25)::numeric::money, int4range(i, i + 10), tsrange(timestamp '2026-01-01', timestamp '2026-01-02'),
	point(i, i * 2), ('<r>' || i || '</r>')::xml,
	CASE WHEN i % 3 = 0 THEN NULL ELSE i END, CASE WHEN i % 3 = 0 THEN NULL ELSE i * 2 END,
	CASE WHEN i % 3 = 0 THEN NULL ELSE 'maybe ' || i END, CASE WHEN i % 3 = 0 THEN NULL ELSE 'v' || i END,
	CASE WHEN i % 3 = 0 THEN NULL ELSE (i / 3.0)::numeric(5, 1) END,
	CASE WHEN i % 3 = 0 THEN NULL ELSE true END, CASE WHEN i % 3 = 0 THEN NULL ELSE date '2025-12-31' - i END,
	CASE WHEN i % 3 = 0 THEN NULL ELSE now() END, CASE WHEN i % 3 = 0 THEN NULL ELSE '{"k": [1, 2]}'::jsonb END,
	CASE WHEN i % 3 = 0 THEN NULL ELSE 'tail ' || i END
FROM generate_series(1, 50) AS i;

CREATE TABLE public.no_pk_log (
	message text,
	level text,
	logged_at timestamptz
);

INSERT INTO public.no_pk_log (message, level, logged_at)
SELECT
	'Message ' || (i % 60),
	(ARRAY['debug', 'info', 'warn', 'error'])[1 + i % 4],
	timestamptz '2026-01-01 00:00:00+00' + ((i % 60) || ' minutes')::interval
FROM generate_series(1, 100) AS i;

CREATE TABLE public.long_text (
	id serial PRIMARY KEY,
	label text NOT NULL,
	body text
);

INSERT INTO public.long_text (label, body) VALUES
	('short', 'Hello world'),
	('long', repeat('Lorem ipsum dolor sit amet, consectetur adipiscing elit. ', 400)),
	('multiline', E'line one\n\tindented with tab\n\tanother\ttab\tseparated\nline four\n\n  trailing spaces  '),
	('unicode', 'Ünïcödé ✓ 日本語 🚀🚀🚀'),
	('empty', '');

-- ---------------------------------------------------------------------------
-- Sequences, triggers, audit
-- ---------------------------------------------------------------------------
CREATE SEQUENCE public.invoice_number_seq START WITH 1000 INCREMENT BY 1;

CREATE TABLE audit.change_log (
	id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
	table_name text NOT NULL,
	operation text NOT NULL,
	row_data jsonb,
	changed_at timestamptz NOT NULL DEFAULT now()
);

CREATE FUNCTION public.touch_updated_at() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
	NEW.updated_at := now();
	RETURN NEW;
END;
$$;

CREATE TRIGGER orders_touch_updated_at
	BEFORE UPDATE ON sales.orders
	FOR EACH ROW EXECUTE FUNCTION public.touch_updated_at();

CREATE FUNCTION public.log_product_change() RETURNS trigger
LANGUAGE plpgsql AS $body$
BEGIN
	IF TG_OP = 'DELETE' THEN
		INSERT INTO audit.change_log (table_name, operation, row_data)
		VALUES (TG_TABLE_NAME, TG_OP, to_jsonb(OLD));
		RETURN OLD;
	END IF;
	INSERT INTO audit.change_log (table_name, operation, row_data)
	VALUES (TG_TABLE_NAME, TG_OP, to_jsonb(NEW));
	RETURN NEW;
END;
$body$;

CREATE TRIGGER products_audit
	AFTER INSERT OR UPDATE OR DELETE ON inventory.products
	FOR EACH ROW EXECUTE FUNCTION public.log_product_change();

-- Exercise the triggers so audit.change_log and orders.updated_at have data.
UPDATE inventory.products SET stock = stock + 1 WHERE sku IN ('SKU-00001', 'SKU-00002', 'SKU-00003');
INSERT INTO inventory.products (sku, name, price, stock) VALUES ('SKU-99999', 'Temporary product', 1.00, 0);
DELETE FROM inventory.products WHERE sku = 'SKU-99999';
UPDATE sales.orders SET note = coalesce(note, 'touched') WHERE id <= 20;

-- ---------------------------------------------------------------------------
-- Views, materialized views, functions
-- ---------------------------------------------------------------------------
CREATE VIEW sales.order_summary AS
SELECT
	u.id AS user_id,
	u.email,
	u.full_name,
	count(o.id) AS order_count,
	coalesce(sum(o.total), 0)::numeric(14, 2) AS lifetime_total,
	max(o.ordered_at) AS last_ordered_at
FROM public.users u
LEFT JOIN sales.orders o ON o.user_id = u.id
GROUP BY u.id, u.email, u.full_name;

CREATE MATERIALIZED VIEW sales.daily_revenue AS
SELECT
	date_trunc('day', ordered_at)::date AS day,
	count(*) AS orders,
	sum(total)::numeric(14, 2) AS revenue
FROM sales.orders
WHERE status IN ('paid', 'shipped')
GROUP BY 1;

CREATE UNIQUE INDEX daily_revenue_day_idx ON sales.daily_revenue (day);

CREATE FUNCTION public.user_display_name(p_user_id bigint) RETURNS text
LANGUAGE sql STABLE AS $$
	SELECT coalesce(full_name, email) FROM public.users WHERE id = p_user_id
$$;

CREATE FUNCTION public.next_invoice_number() RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
	prefix text := 'INV;';
	seq_value bigint;
	label text;
BEGIN
	seq_value := nextval('public.invoice_number_seq');
	label := prefix || lpad(seq_value::text, 8, '0');
	IF seq_value < 0 THEN
		RAISE EXCEPTION 'negative sequence; aborting';
	END IF;
	RETURN label;
END;
$$;

CREATE FUNCTION sales.order_total_for_user(p_user_id bigint) RETURNS numeric
LANGUAGE plpgsql STABLE AS $body$
DECLARE
	result numeric;
BEGIN
	SELECT coalesce(sum(total), 0) INTO result FROM sales.orders WHERE user_id = p_user_id;
	-- a dollar-quoted nested literal: $$ not allowed here, so use a tagged one
	PERFORM $inner$semi;colon$inner$;
	RETURN result;
END;
$body$;

-- ---------------------------------------------------------------------------
-- Comments
-- ---------------------------------------------------------------------------
COMMENT ON TABLE public.users IS 'Application users with a wide variety of column types';
COMMENT ON TABLE sales.orders IS 'Customer orders; status uses the sales.order_status enum';
COMMENT ON COLUMN public.users.email IS 'Unique login email address';
COMMENT ON COLUMN public.users.settings IS 'Free-form user preferences (jsonb)';
COMMENT ON COLUMN sales.orders.total IS 'Order total in EUR';
COMMENT ON COLUMN inventory.products.attributes IS 'Searchable product attributes (GIN indexed)';

-- ---------------------------------------------------------------------------
-- Read-only role
-- ---------------------------------------------------------------------------
DO $$
BEGIN
	IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'pgblade_readonly') THEN
		CREATE ROLE pgblade_readonly LOGIN PASSWORD 'pgblade_readonly';
	END IF;
END
$$;

GRANT CONNECT ON DATABASE pgblade_test TO pgblade_readonly;
GRANT USAGE ON SCHEMA public, sales, inventory, audit TO pgblade_readonly;
GRANT SELECT ON ALL TABLES IN SCHEMA public, sales, inventory, audit TO pgblade_readonly;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA public, sales, inventory, audit TO pgblade_readonly;

-- ---------------------------------------------------------------------------
-- Second database
-- ---------------------------------------------------------------------------
CREATE DATABASE pgblade_test_2;
\connect pgblade_test_2
CREATE TABLE public.notes (id serial PRIMARY KEY, body text);
INSERT INTO public.notes (body) SELECT 'Note ' || i FROM generate_series(1, 10) AS i;
\connect pgblade_test

ANALYZE;
