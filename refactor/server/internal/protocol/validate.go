package protocol

import (
	"fmt"
	"regexp"
	"strings"
	"unicode/utf8"
)

var identifierPattern = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$`)
var sha256Pattern = regexp.MustCompile(`^[0-9a-f]{64}$`)

// ValidationError is a 400 bad_request with a stable machine-readable reason.
type ValidationError struct {
	Message string
	Details map[string]any
}

func (e *ValidationError) Error() string { return e.Message }

func invalid(format string, args ...any) *ValidationError {
	return &ValidationError{Message: fmt.Sprintf(format, args...), Details: map[string]any{}}
}

// ValidateIdentifier accepts workspace and device identifiers. Identifiers are
// also used as filesystem directory names, so the set is intentionally small.
func ValidateIdentifier(kind, value string) *ValidationError {
	if !identifierPattern.MatchString(value) || value == "." || value == ".." {
		return invalid("%s %q is invalid; use 1-128 characters from A-Z, a-z, 0-9, '_', '.' or '-'", kind, value)
	}
	return nil
}

// ValidatePath enforces a relative, slash-separated, traversal-free path.
func ValidatePath(path string) *ValidationError {
	if path == "" {
		return invalid("operation.path is required")
	}
	if len(path) > 4096 {
		return invalid("operation.path is too long")
	}
	if !utf8.ValidString(path) {
		return invalid("operation.path is not valid UTF-8")
	}
	if strings.HasPrefix(path, "/") || strings.HasSuffix(path, "/") {
		return invalid("operation.path must be a relative path without a trailing slash")
	}
	if strings.ContainsAny(path, "\\:") {
		return invalid("operation.path must use '/' separators and cannot contain '\\' or ':'")
	}
	for _, r := range path {
		if r < 0x20 || r == 0x7f {
			return invalid("operation.path contains a control character")
		}
	}
	for _, segment := range strings.Split(path, "/") {
		if segment == "" || segment == "." || segment == ".." {
			return invalid("operation.path contains an empty or relative segment")
		}
	}
	return nil
}

// ValidateSHA256 accepts the lowercase hexadecimal object hash used by the
// protocol.
func ValidateSHA256(value string) *ValidationError {
	if !sha256Pattern.MatchString(value) {
		return invalid("sha256 must be 64 lowercase hexadecimal characters")
	}
	return nil
}

// ValidateStream accepts the P1 event stream.
func ValidateStream(stream string) *ValidationError {
	if stream != StreamFiles {
		return invalid("stream %q is not supported in P1; expected %q", stream, StreamFiles)
	}
	return nil
}

// Validate checks the file operation request before it reaches the store.
func (r *FileOperationRequest) Validate() *ValidationError {
	if r.OperationID == "" || len(r.OperationID) > 200 {
		return invalid("operation_id must be 1-200 bytes")
	}
	for _, c := range r.OperationID {
		if c < 0x20 || c == 0x7f {
			return invalid("operation_id contains a control character")
		}
	}
	if r.Branch == "" || len(r.Branch) > 200 {
		return invalid("branch must be 1-200 bytes")
	}
	// A replay of an already-committed operation does not need a valid lease
	// (protocol 5.4). An absent lease is rejected by the store only when the
	// operation is new.
	if r.Lease != nil {
		if r.Lease.LeaseID == "" {
			return invalid("lease.lease_id is required")
		}
		if r.Lease.FencingToken < 0 {
			return invalid("lease.fencing_token must not be negative")
		}
	}

	op := r.Operation
	switch op.Type {
	case TypeCreated, TypeUpdated:
		if err := ValidatePath(op.Path); err != nil {
			return err
		}
		if op.BaseVersion == nil || *op.BaseVersion < 0 {
			return invalid("operation.base_version must be a non-negative integer")
		}
		if err := ValidateSHA256(op.SHA256); err != nil {
			return err
		}
		if op.Size == nil || *op.Size < 0 {
			return invalid("operation.size must be a non-negative integer")
		}
	case TypeDeleted:
		if err := ValidatePath(op.Path); err != nil {
			return err
		}
		if op.BaseVersion == nil || *op.BaseVersion < 1 {
			return invalid("operation.base_version must be the current active version")
		}
	case TypeRenamed:
		if err := ValidatePath(op.FromPath); err != nil {
			return err
		}
		if err := ValidatePath(op.Path); err != nil {
			return err
		}
		if op.FromPath == op.Path {
			return invalid("operation.from_path and operation.path must differ")
		}
		if op.FromBaseVersion == nil || *op.FromBaseVersion < 1 {
			return invalid("operation.from_base_version must be the current source version")
		}
		if op.BaseVersion == nil || *op.BaseVersion < 0 {
			return invalid("operation.base_version must be a non-negative integer")
		}
		if err := ValidateSHA256(op.SHA256); err != nil {
			return err
		}
		if op.Size == nil || *op.Size < 0 {
			return invalid("operation.size must be a non-negative integer")
		}
	default:
		return invalid("operation.type must be one of file.created, file.updated, file.deleted, file.renamed")
	}
	return nil
}
