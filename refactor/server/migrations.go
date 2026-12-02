// Package server exposes the embedded PostgreSQL migrations for the LANXI
// coordination service.
package server

import "embed"

// Migrations contains the ordered PostgreSQL migration scripts.
//
//go:embed migrations/*.sql
var Migrations embed.FS
