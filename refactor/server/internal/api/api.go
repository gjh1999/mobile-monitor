// Package api exposes the P1 HTTP protocol over the PostgreSQL store.
package api

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"os"
	"strings"
	"time"

	"lanxi/server/internal/protocol"
	"lanxi/server/internal/store"
)

// Options configures the HTTP server.
type Options struct {
	Store                          *store.Store
	Now                            func() time.Time
	SnapshotRetention              time.Duration
	ManifestPageSize               int
	MaxObjectBytes                 int64
	DiagnosticWorkspace            string
	DiagnosticUntil                time.Time
	Logger                         *slog.Logger
	FaultAfterObjectBeforeTx       bool
	FaultAfterCommitBeforeResponse bool
}

// Server implements the protocol handlers.
type Server struct {
	store *store.Store
	opts  Options
}

// New creates a Server. Tests may supply a deterministic Now function.
func New(opts Options) *Server {
	if opts.Now == nil {
		opts.Now = time.Now
	}
	if opts.SnapshotRetention <= 0 {
		opts.SnapshotRetention = 24 * time.Hour
	}
	if opts.ManifestPageSize <= 0 {
		opts.ManifestPageSize = 1000
	}
	if opts.MaxObjectBytes <= 0 {
		opts.MaxObjectBytes = 512 << 20
	}
	if opts.Logger == nil {
		opts.Logger = slog.New(slog.NewTextHandler(io.Discard, nil))
	}
	return &Server{store: opts.Store, opts: opts}
}

// Handler returns the router.
func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /healthz", s.wrap(s.handleHealthz))
	mux.HandleFunc("PUT /api/v1/workspaces/{workspaceID}/objects/{sha256}", s.wrap(s.handleUploadObject))
	mux.HandleFunc("GET /api/v1/workspaces/{workspaceID}/objects/{sha256}", s.wrap(s.handleDownloadObject))
	mux.HandleFunc("POST /api/v1/workspaces/{workspaceID}/files/operations", s.wrap(s.handleFileOperation))
	mux.HandleFunc("GET /api/v1/workspaces/{workspaceID}/operations/{operationID}", s.wrap(s.handleReceipt))
	mux.HandleFunc("GET /api/v1/workspaces/{workspaceID}/events", s.wrap(s.handleEvents))
	mux.HandleFunc("POST /api/v1/workspaces/{workspaceID}/ack", s.wrap(s.handleAck))
	mux.HandleFunc("POST /api/v1/workspaces/{workspaceID}/lease/acquire", s.wrap(s.handleLeaseAcquire))
	mux.HandleFunc("POST /api/v1/workspaces/{workspaceID}/lease/renew", s.wrap(s.handleLeaseRenew))
	mux.HandleFunc("POST /api/v1/workspaces/{workspaceID}/lease/release", s.wrap(s.handleLeaseRelease))
	mux.HandleFunc("GET /api/v1/workspaces/{workspaceID}/manifest", s.wrap(s.handleManifest))
	mux.HandleFunc("POST /api/v1/conversations/events", s.wrap(s.handleConversationEvent))
	mux.HandleFunc("GET /api/v1/conversations", s.wrap(s.handleConversationList))
	mux.HandleFunc("GET /api/v1/conversations/{threadID}", s.wrap(s.handleConversationDetail))
	mux.HandleFunc("GET /api/v1/conversations/{threadID}/events", s.wrap(s.handleConversationEvents))
	mux.HandleFunc("POST /api/v1/conversations/{threadID}/deletions", s.wrap(s.handleConversationDeletion))
	mux.HandleFunc("GET /api/v1/conversations/{threadID}/deletions/{deletionID}", s.wrap(s.handleConversationDeletionProgress))
	mux.HandleFunc("POST /api/v1/conversations/{threadID}/deletions/{deletionID}/ack", s.wrap(s.handleConversationDeletionAck))
	mux.HandleFunc("POST /api/v1/workspaces/{workspaceID}/handoff", s.wrap(s.handleHandoff))
	mux.HandleFunc("GET /api/v1/workspaces/{workspaceID}/handoff/{handoffID}", s.wrap(s.handleHandoffQuery))
	mux.HandleFunc("POST /api/v1/workspaces/{workspaceID}/approvals", s.wrap(s.handleApprovalRequest))
	mux.HandleFunc("POST /api/v1/workspaces/{workspaceID}/approvals/{requestID}/decision", s.wrap(s.handleApprovalDecision))
	mux.HandleFunc("POST /api/v1/workspaces/{workspaceID}/approvals/{requestID}/decision/{decisionID}/receipt", s.wrap(s.handleApprovalReceipt))
	mux.HandleFunc("GET /api/v1/workspaces/{workspaceID}/approvals/{requestID}/decision/{decisionID}", s.wrap(s.handleApprovalDecisionQuery))
	return mux
}

func (s *Server) now() time.Time { return s.opts.Now().UTC() }

func (s *Server) handleHealthz(w http.ResponseWriter, r *http.Request) {
	ctx, cancel := context.WithTimeout(r.Context(), 2*time.Second)
	defer cancel()
	if err := s.store.Ping(ctx); err != nil {
		writeJSON(w, http.StatusServiceUnavailable, map[string]any{"status": "unavailable"})
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"status": "ready"})
}

func (s *Server) authenticate(w http.ResponseWriter, r *http.Request, workspaceID string) (*store.Device, *store.Workspace, bool) {
	token := bearerToken(r)
	device, workspace, err := s.store.AuthenticateWorkspace(r.Context(), token, workspaceID)
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return nil, nil, false
	}
	return device, workspace, true
}

func bearerToken(r *http.Request) string {
	header := r.Header.Get("Authorization")
	const prefix = "Bearer "
	if !strings.HasPrefix(header, prefix) {
		return ""
	}
	return strings.TrimSpace(strings.TrimPrefix(header, prefix))
}

func decodeJSON(w http.ResponseWriter, r *http.Request, value any) bool {
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<20))
	if err := decoder.Decode(value); err != nil {
		writeBadRequest(w, "", "Request body is not valid JSON: "+err.Error())
		return false
	}
	var extra any
	if err := decoder.Decode(&extra); err != io.EOF {
		writeBadRequest(w, "", "Request body must contain exactly one JSON object.")
		return false
	}
	return true
}

func writeJSON(w http.ResponseWriter, status int, value any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(value)
}

func writeBadRequest(w http.ResponseWriter, workspaceID, message string) {
	writeJSON(w, http.StatusBadRequest, protocol.ErrorEnvelope{Error: protocol.ErrorBody{
		Code:        "bad_request",
		Message:     message,
		Retryable:   false,
		WorkspaceID: workspaceID,
		Details:     map[string]any{},
	}})
}

func (s *Server) writeStoreError(w http.ResponseWriter, workspaceID string, err *store.Error) {
	if err == nil {
		return
	}
	if err.Cause != nil {
		s.opts.Logger.Error("request failed", "code", err.Code, "workspace", workspaceID, "error", err.Cause)
	}
	details := err.Details
	if details == nil {
		details = map[string]any{}
	}
	writeJSON(w, statusForCode(err.Code), protocol.ErrorEnvelope{Error: protocol.ErrorBody{
		Code:        err.Code,
		Message:     err.Message,
		Retryable:   err.Retryable,
		WorkspaceID: workspaceID,
		Details:     details,
	}})
}

func statusForCode(code string) int {
	switch code {
	case "bad_request", "object_hash_mismatch":
		return http.StatusBadRequest
	case "unauthorized":
		return http.StatusUnauthorized
	case "forbidden", "lease_required", "lease_expired", "lease_fenced",
		"handoff_not_source", "handoff_not_target", "handoff_not_participant", "approval_not_source":
		return http.StatusForbidden
	case "receipt_not_found", "object_not_found", "thread_not_found", "target_thread_not_found",
		"deletion_not_found", "handoff_not_found", "approval_not_found", "decision_not_found":
		return http.StatusNotFound
	case "operation_id_conflict", "base_version_mismatch", "branch_mismatch", "object_missing",
		"lease_held", "ack_regression", "ack_ahead",
		"event_id_conflict", "deletion_id_conflict", "thread_already_deleted",
		"summary_mismatch", "summary_target_not_found", "target_thread_deleted",
		"operation_conflict", "handoff_state_conflict", "stale_fencing_token",
		"handoff_inventory_mismatch", "handoff_manifest_mismatch", "handoff_snapshot_mismatch",
		"handoff_lease_expired", "handoff_reserved", "handoff_snapshot_frozen", "target_unverified",
		"approval_request_conflict", "approval_already_decided", "decision_conflict",
		"approval_request_mismatch", "native_verification_required", "decision_execution_conflict":
		return http.StatusConflict
	case "history_expired", "object_expired", "snapshot_expired", "conversation_deleted", "approval_expired":
		return http.StatusGone
	case "rate_limited":
		return http.StatusTooManyRequests
	case "storage_exhausted":
		return http.StatusInsufficientStorage
	default:
		return http.StatusInternalServerError
	}
}

type statusRecorder struct {
	http.ResponseWriter
	status int
}

func (r *statusRecorder) WriteHeader(status int) {
	r.status = status
	r.ResponseWriter.WriteHeader(status)
}

func (s *Server) wrap(handler http.HandlerFunc) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		start := time.Now()
		recorder := &statusRecorder{ResponseWriter: w, status: http.StatusOK}
		defer func() {
			if value := recover(); value != nil {
				s.opts.Logger.Error("panic in handler", "panic", fmt.Sprintf("%v", value), "path", r.URL.Path)
				writeJSON(recorder, http.StatusInternalServerError, protocol.ErrorEnvelope{Error: protocol.ErrorBody{
					Code:      "internal_error",
					Message:   "Internal error.",
					Retryable: true,
					Details:   map[string]any{},
				}})
			}
			s.opts.Logger.Info("request", "method", r.Method, "path", r.URL.Path, "status", recorder.status, "duration_ms", time.Since(start).Milliseconds())
		}()
		handler(recorder, r)
	}
}

func (s *Server) crash(reason string) {
	s.opts.Logger.Error("test fault injection exiting process", "reason", reason)
	os.Exit(70)
}
