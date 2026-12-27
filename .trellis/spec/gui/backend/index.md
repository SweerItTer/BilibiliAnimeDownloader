# Backend Development Guidelines

> Best practices for backend development in this project.

---

## Overview

This directory contains guidelines for backend development. Fill in each file with your project's specific conventions.

---

## Guidelines Index

| Guide | Description | Status |
|-------|-------------|--------|
| [Directory Structure](./directory-structure.md) | Module organization and file layout | To fill |
| [Database Guidelines](./database-guidelines.md) | ORM patterns, queries, migrations | To fill |
| [Error Handling](./error-handling.md) | Error types, handling strategies | To fill |
| [Quality Guidelines](./quality-guidelines.md) | Code standards, forbidden patterns | To fill |
| [Logging Guidelines](./logging-guidelines.md) | Structured logging, log levels | To fill |
| [Shared Update Protocol](../../bili_core/backend/update-protocol.md) | Core static catalog, descriptor identity and installation transaction | Required |
| [GUI update integration](update-protocol.md) | Host runtime ownership, headless GUI doctor, preferences, versioned package and restart | Implemented; runtime evidence recorded separately |
| [Shared search sorting](../../bili_core/backend/search-sorting.md) | Core-supported choices, page-one sort changes and submitted-query pagination | Implemented contract; verification recorded separately |
| [Native browse/download interaction](browse-download-ux.md) | Approved header/grid/detail/bulk/history/account flow, async intent, native QR sign-in and verification-required stop | Implemented contract; verification recorded separately |

---

## How to Fill These Guidelines

For each guideline file:

1. Document your project's **actual conventions** (not ideals)
2. Include **code examples** from your codebase
3. List **forbidden patterns** and why
4. Add **common mistakes** your team has made

The goal is to help AI assistants and new team members understand how YOUR project works.

---

**Language**: All documentation should be written in **English**.
