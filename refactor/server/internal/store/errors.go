package store

import "fmt"

// Error is a protocol-mapped failure returned by the store.
type Error struct {
	Code      string
	Message   string
	Retryable bool
	Details   map[string]any
	// Cause is retained for server-side logging and is never serialized.
	Cause error
}

func (e *Error) Error() string {
	if e == nil {
		return "<nil>"
	}
	return fmt.Sprintf("%s: %s", e.Code, e.Message)
}

// NewError builds a store error with a non-nil details map.
func NewError(code, message string, retryable bool, details map[string]any) *Error {
	if details == nil {
		details = map[string]any{}
	}
	return &Error{Code: code, Message: message, Retryable: retryable, Details: details}
}

// AsError extracts a protocol store error.
func AsError(err error) (*Error, bool) {
	if err == nil {
		return nil, false
	}
	value, ok := err.(*Error)
	return value, ok
}

func internalError(operation string, err error) *Error {
	value := NewError("internal_error", "Internal error while "+operation+".", true, map[string]any{
		"operation": operation,
	})
	value.Cause = err
	return value
}
