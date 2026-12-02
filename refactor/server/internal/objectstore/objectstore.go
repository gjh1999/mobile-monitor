// Package objectstore persists immutable, content-addressed file objects on a
// local filesystem. Writes are verified by length and SHA-256, fsynced, then
// atomically renamed into place.
package objectstore

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

var (
	// ErrHashMismatch reports uploaded bytes whose SHA-256 differs from the
	// hash in the request path.
	ErrHashMismatch = errors.New("object hash mismatch")
	// ErrSizeMismatch reports uploaded bytes whose length differs from the
	// declared size.
	ErrSizeMismatch = errors.New("object size mismatch")
)

// Store owns the object root and a per-workspace mutex. The mutex serializes
// uploads with cleanup so a file cannot be reclaimed while becoming referenced.
type Store struct {
	root  string
	tmp   string
	mu    sync.Mutex
	locks map[string]*sync.Mutex
}

// New creates the object layout under root.
func New(root string) (*Store, error) {
	absolute, err := filepath.Abs(root)
	if err != nil {
		return nil, err
	}
	tmp := filepath.Join(absolute, "tmp")
	if err := os.MkdirAll(tmp, 0o755); err != nil {
		return nil, err
	}
	return &Store{root: absolute, tmp: tmp, locks: make(map[string]*sync.Mutex)}, nil
}

// Root returns the absolute object root.
func (s *Store) Root() string { return s.root }

// Lock locks all object mutations for one workspace and returns the unlock
// function. Uploads and reclamation must hold this lock across their database
// state change.
func (s *Store) Lock(workspaceID string) func() {
	s.mu.Lock()
	lock := s.locks[workspaceID]
	if lock == nil {
		lock = &sync.Mutex{}
		s.locks[workspaceID] = lock
	}
	s.mu.Unlock()
	lock.Lock()
	return lock.Unlock
}

func (s *Store) workspaceDir(workspaceID string) string {
	return filepath.Join(s.root, workspaceID)
}

func (s *Store) objectPath(workspaceID, hash string) string {
	return filepath.Join(s.workspaceDir(workspaceID), hash)
}

// Put stores content under its SHA-256. It returns created=false when an
// identical durable object already exists. The caller must hold the workspace
// lock if the database reference is being changed at the same time.
func (s *Store) Put(workspaceID, expectedHash string, expectedSize int64, reader io.Reader) (created bool, err error) {
	target := s.objectPath(workspaceID, expectedHash)
	if info, statErr := os.Stat(target); statErr == nil {
		ok, verifyErr := verifyFile(target, expectedHash, expectedSize)
		if verifyErr == nil && ok {
			// Drain the body so HTTP keep-alive remains usable.
			_, _ = io.Copy(io.Discard, reader)
			return false, nil
		}
		if info != nil && !info.IsDir() {
			_ = os.Remove(target)
		}
	}

	temp, err := os.CreateTemp(s.tmp, "object-*")
	if err != nil {
		return false, err
	}
	tempName := temp.Name()
	cleanup := func() {
		_ = temp.Close()
		_ = os.Remove(tempName)
	}

	hasher := sha256.New()
	written, err := io.Copy(io.MultiWriter(temp, hasher), reader)
	if err != nil {
		cleanup()
		return false, err
	}
	actualHash := hex.EncodeToString(hasher.Sum(nil))
	if written != expectedSize {
		cleanup()
		return false, fmt.Errorf("%w: got %d bytes, want %d", ErrSizeMismatch, written, expectedSize)
	}
	if actualHash != expectedHash {
		cleanup()
		return false, fmt.Errorf("%w: got %s, want %s", ErrHashMismatch, actualHash, expectedHash)
	}
	if err := temp.Sync(); err != nil {
		cleanup()
		return false, err
	}
	if err := temp.Close(); err != nil {
		_ = os.Remove(tempName)
		return false, err
	}
	if err := os.MkdirAll(s.workspaceDir(workspaceID), 0o755); err != nil {
		_ = os.Remove(tempName)
		return false, err
	}
	if _, err := os.Stat(target); err == nil {
		_ = os.Remove(target)
	}
	if err := os.Rename(tempName, target); err != nil {
		_ = os.Remove(tempName)
		return false, err
	}
	syncDir(s.workspaceDir(workspaceID))
	return true, nil
}

// Open verifies the stored bytes and returns a seekable file positioned at the
// beginning.
func (s *Store) Open(workspaceID, hash string) (*os.File, int64, error) {
	path := s.objectPath(workspaceID, hash)
	file, err := os.Open(path)
	if err != nil {
		return nil, 0, err
	}
	info, err := file.Stat()
	if err != nil {
		_ = file.Close()
		return nil, 0, err
	}
	hasher := sha256.New()
	if _, err := io.Copy(hasher, file); err != nil {
		_ = file.Close()
		return nil, 0, err
	}
	if hex.EncodeToString(hasher.Sum(nil)) != hash {
		_ = file.Close()
		return nil, 0, fmt.Errorf("%w: stored bytes for %s do not match", ErrHashMismatch, hash)
	}
	if _, err := file.Seek(0, io.SeekStart); err != nil {
		_ = file.Close()
		return nil, 0, err
	}
	return file, info.Size(), nil
}

// Stat returns the size of a stored object.
func (s *Store) Stat(workspaceID, hash string) (int64, error) {
	info, err := os.Stat(s.objectPath(workspaceID, hash))
	if err != nil {
		return 0, err
	}
	return info.Size(), nil
}

// Exists reports whether a stored file exists with the expected size.
func (s *Store) Exists(workspaceID, hash string, size int64) bool {
	ok, err := verifyFile(s.objectPath(workspaceID, hash), hash, size)
	return err == nil && ok
}

// Delete removes a stored object. Missing files are not an error.
func (s *Store) Delete(workspaceID, hash string) error {
	err := os.Remove(s.objectPath(workspaceID, hash))
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	return err
}

// ListHashes returns the object file names currently stored for a workspace.
// Missing workspace directories yield an empty list.
func (s *Store) ListHashes(workspaceID string) ([]string, error) {
	entries, err := os.ReadDir(s.workspaceDir(workspaceID))
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	hashes := make([]string, 0, len(entries))
	for _, entry := range entries {
		if entry.IsDir() {
			continue
		}
		hashes = append(hashes, entry.Name())
	}
	return hashes, nil
}

// CleanTemp removes stale temporary upload files.
func (s *Store) CleanTemp(olderThan time.Duration, now time.Time) (int, error) {
	entries, err := os.ReadDir(s.tmp)
	if err != nil {
		return 0, err
	}
	removed := 0
	for _, entry := range entries {
		if entry.IsDir() {
			continue
		}
		info, err := entry.Info()
		if err != nil {
			continue
		}
		if now.Sub(info.ModTime()) < olderThan {
			continue
		}
		if err := os.Remove(filepath.Join(s.tmp, entry.Name())); err == nil {
			removed++
		}
	}
	return removed, nil
}

func verifyFile(path, expectedHash string, expectedSize int64) (bool, error) {
	file, err := os.Open(path)
	if err != nil {
		return false, err
	}
	defer file.Close()
	info, err := file.Stat()
	if err != nil {
		return false, err
	}
	if info.Size() != expectedSize {
		return false, nil
	}
	hasher := sha256.New()
	if _, err := io.Copy(hasher, file); err != nil {
		return false, err
	}
	return strings.EqualFold(hex.EncodeToString(hasher.Sum(nil)), expectedHash), nil
}

func syncDir(dir string) {
	handle, err := os.Open(dir)
	if err != nil {
		return
	}
	_ = handle.Sync()
	_ = handle.Close()
}
