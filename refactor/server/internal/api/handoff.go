package api

import (
	"net/http"

	"lanxi/server/internal/protocol"
)

// handleHandoff advances one handoff state machine step. The authenticated
// device is the actor; the request never supplies its own identity.
func (s *Server) handleHandoff(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	device, _, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	var request protocol.HandoffRequest
	if !decodeJSON(w, r, &request) {
		return
	}
	if validation := request.Validate(); validation != nil {
		writeBadRequest(w, workspaceID, validation.Message)
		return
	}
	digest, err := protocol.HandoffRequestDigest(workspaceID, &request)
	if err != nil {
		writeBadRequest(w, workspaceID, "The handoff request could not be normalized: "+err.Error())
		return
	}
	receipt, storeErr := s.store.ApplyHandoff(r.Context(), workspaceID, device, &request, digest, s.now())
	if storeErr != nil {
		s.writeStoreError(w, workspaceID, storeErr)
		return
	}
	writeJSON(w, http.StatusOK, receipt)
}

// handleHandoffQuery returns the persisted record, including an abnormal
// LEASE_EXPIRED state and the original checkpoint.
func (s *Server) handleHandoffQuery(w http.ResponseWriter, r *http.Request) {
	workspaceID := r.PathValue("workspaceID")
	device, _, ok := s.authenticate(w, r, workspaceID)
	if !ok {
		return
	}
	handoffID := r.PathValue("handoffID")
	record, err := s.store.GetHandoff(r.Context(), workspaceID, handoffID, device.ID, s.now())
	if err != nil {
		s.writeStoreError(w, workspaceID, err)
		return
	}
	writeJSON(w, http.StatusOK, record)
}
