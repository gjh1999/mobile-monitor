package protocol

import (
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"sort"
	"strconv"
	"strings"
)

// RequestDigest implements protocol-v0 section 3.2. The canonical object is a
// compact JSON object with keys sorted by Unicode code point, no whitespace,
// raw UTF-8 strings and decimal integers. Fields that are empty or absent are
// omitted. The lease is never part of the digest.
func RequestDigest(workspaceID, deviceID, branch, operationID string, op Operation) string {
	sum := sha256.Sum256([]byte(CanonicalString(workspaceID, deviceID, branch, operationID, op)))
	return hex.EncodeToString(sum[:])
}

// CanonicalString returns the exact UTF-8 bytes hashed for request_digest.
func CanonicalString(workspaceID, deviceID, branch, operationID string, op Operation) string {
	canonical := canonObject{
		"branch":       branch,
		"device_id":    deviceID,
		"operation":    canonicalOperation(op),
		"operation_id": operationID,
		"workspace_id": workspaceID,
	}
	var b strings.Builder
	writeCanonical(&b, canonical)
	return b.String()
}

func canonicalOperation(op Operation) canonObject {
	obj := canonObject{
		"type": op.Type,
	}
	if op.Path != "" {
		obj["path"] = op.Path
	}
	if op.BaseVersion != nil {
		obj["base_version"] = *op.BaseVersion
	}
	if op.FromPath != "" {
		obj["from_path"] = op.FromPath
	}
	if op.FromBaseVersion != nil {
		obj["from_base_version"] = *op.FromBaseVersion
	}
	switch op.Type {
	case TypeCreated, TypeUpdated:
		if op.SHA256 != "" {
			obj["sha256"] = op.SHA256
		}
		if op.Size != nil {
			obj["size"] = *op.Size
		}
	case TypeRenamed:
		if op.SHA256 != "" {
			obj["sha256"] = op.SHA256
		}
		if op.Size != nil {
			obj["size"] = *op.Size
		}
	case TypeDeleted:
		// file.deleted binds only type, path and base_version.
	}
	return obj
}

type canonObject map[string]any

func writeCanonical(b *strings.Builder, value any) {
	switch v := value.(type) {
	case canonObject:
		keys := make([]string, 0, len(v))
		for key := range v {
			keys = append(keys, key)
		}
		sort.Strings(keys)
		b.WriteByte('{')
		for i, key := range keys {
			if i > 0 {
				b.WriteByte(',')
			}
			writeJSONString(b, key)
			b.WriteByte(':')
			writeCanonical(b, v[key])
		}
		b.WriteByte('}')
	case string:
		writeJSONString(b, v)
	case int64:
		b.WriteString(strconv.FormatInt(v, 10))
	case int:
		b.WriteString(strconv.Itoa(v))
	default:
		panic(fmt.Sprintf("unsupported canonical value %T", value))
	}
}

func writeJSONString(b *strings.Builder, value string) {
	b.WriteByte('"')
	for _, r := range value {
		switch r {
		case '"':
			b.WriteString(`\"`)
		case '\\':
			b.WriteString(`\\`)
		case '\b':
			b.WriteString(`\b`)
		case '\f':
			b.WriteString(`\f`)
		case '\n':
			b.WriteString(`\n`)
		case '\r':
			b.WriteString(`\r`)
		case '\t':
			b.WriteString(`\t`)
		default:
			if r < 0x20 {
				fmt.Fprintf(b, `\u%04x`, r)
			} else {
				b.WriteRune(r)
			}
		}
	}
	b.WriteByte('"')
}
