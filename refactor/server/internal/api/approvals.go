package api

import (
	"net/http"

	"lanxi/server/internal/protocol"
)

// handleApprovalRequest registers the source-side request that a later
// decision binds to. The P3 protocol only freezes the decision endpoint; this
// extension is documented in refactor/server/README.md.
func (s *Server) handleApprovalRequest(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	device, _, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	var request protocol.ApprovalRequestCreate
	if !decodeJSON(w, r, &request) {
		return
	}
	if validation := request.Validate(s.now().Unix()); validation != nil {
		writeBadRequest(w, workspaceID, validation.Message)
		return
	}
	record, err := s.store.RegisterApproval(r.Context(), workspaceID, device, &request, s.now())
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, record)
}

// handleApprovalDecision submits accept_once or deny for one source request.
func (s *Server) handleApprovalDecision(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	device, _, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	var request protocol.ApprovalDecisionRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if validation := request.Validate(); validation != nil {
		writeBadRequest(w, workspaceID, validation.Message)
		return
	}
	record, err := s.store.SubmitApprovalDecision(
		r.Context(), workspaceID, device, r.PathValue("requestID"), &request, s.now(),
	)
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, record)
}

// handleApprovalReceipt reports executed, rejected or unknown for one decision.
func (s *Server) handleApprovalReceipt(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	device, _, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	var request protocol.ApprovalExecutionRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if validation := request.Validate(); validation != nil {
		writeBadRequest(w, workspaceID, validation.Message)
		return
	}
	record, err := s.store.ReportApprovalExecution(
		r.Context(), workspaceID, device, r.PathValue("requestID"), r.PathValue("decisionID"), &request, s.now(),
	)
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, record)
}

// handleApprovalDecisionQuery returns the durable decision and receipt.
func (s *Server) handleApprovalDecisionQuery(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	if _, _, ok := s.authenticate(w, r, workspaceID); !ok {
		return
	}
	record, err := s.store.GetApprovalDecision(
		r.Context(), workspaceID, r.PathValue("requestID"), r.PathValue("decisionID"),
	)
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, record)
}
