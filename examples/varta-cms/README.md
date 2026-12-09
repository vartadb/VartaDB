# VartaPress — WordPress-style CMS Example for VartaDB

`varta-cms` is a lightweight, self-contained CMS web application built with **Rust + Axum + embedded `varta-core`**. It demonstrates how to build a dynamic website and admin panel backed by VartaDB collections (`site_settings`, `nav_items`, `pages`, `posts`).

## Features

- **Public Website (`/`, `/p/{slug}`, `/blog`, `/blog/{slug}`):** Server-rendered HTML pages with dynamic navigation menu, hero banners, Markdown-style content (`#`, `##`, `-`), and blog posts.
- **CMS Admin (`/admin`):**
  - **Dashboard:** Overview of pages, blog posts, and navigation links.
  - **Pages (Struktur):** Create, edit, publish/draft, and delete custom web pages (`/p/{slug}`).
  - **Posts (Blog):** Create, edit, publish/draft, and delete articles.
  - **Menus / Navbar:** Add, reorder (`sort_order`), and remove header navigation links without touching code.
  - **Site Settings:** Customize site title, tagline, accent color, and footer text.

## Quick Start

### In-Memory Mode (Zero Config)

```sh
cargo run -p varta-cms
```

- Public Website: **http://127.0.0.1:8091**
- CMS Admin Panel: **http://127.0.0.1:8091/admin**

### Disk Mode (Persistent & Encrypted)

```sh
cargo run -p varta-cli -- init --data-dir ./varta_cms_data --key-file ./varta_cms.key
cargo run -p varta-cms -- --data-dir ./varta_cms_data --key-file ./varta_cms.key --bind 127.0.0.1:8091
```
