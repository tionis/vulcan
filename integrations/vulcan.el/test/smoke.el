;;; smoke.el --- Headless smoke test for vulcan.el  -*- lexical-binding: t; -*-

;; Against a real `vulcan' binary and the built-in Eglot (Emacs 29+):
;;
;;   VULCAN_BIN=/path/to/vulcan VULCAN_SMOKE_LOG=/tmp/log \
;;   emacs --batch -Q -l test/smoke.el
;;
;; Byte-compiles the package (warnings fail), builds a temporary vault,
;; starts the language server through the package, and exercises
;; rendering, the backlink lens, the CLI wrapper, doctor, task toggling,
;; renames and moves, templates, capture, periodic notes, section
;; extraction, scans, and health.  The log ends with `all checks passed',
;; and Emacs exits non-zero when a check fails.

;;; Code:

(require 'cl-lib)

(defvar vulcan-smoke-binary (getenv "VULCAN_BIN"))
(defvar vulcan-smoke-log (getenv "VULCAN_SMOKE_LOG"))
(defvar vulcan-smoke-root
  (file-name-directory (directory-file-name
                        (file-name-directory (or load-file-name buffer-file-name)))))
(defvar vulcan-smoke-failures 0)
(defvar vulcan-smoke-vault (file-name-as-directory (make-temp-file "vulcan-smoke" t)))

(defun vulcan-smoke-log (format-string &rest args)
  (let ((line (concat (apply #'format format-string args) "\n")))
    (write-region line nil vulcan-smoke-log t 'silent)))

(defun vulcan-smoke-check (condition message)
  (if condition
      (vulcan-smoke-log "ok   %s" message)
    (cl-incf vulcan-smoke-failures)
    (vulcan-smoke-log "FAIL %s" message))
  condition)

(defun vulcan-smoke-wait (condition &optional timeout)
  "Process server messages and timers until CONDITION holds."
  (let ((deadline (+ (float-time) (or timeout 15))))
    (while (and (not (funcall condition)) (< (float-time) deadline))
      (accept-process-output nil 0.05)
      ;; Batch Emacs has no command loop: run what it would.
      (run-hooks 'post-command-hook)
      (vulcan-smoke-run-timers))
    (funcall condition)))

(defun vulcan-smoke-run-timers ()
  "Run timers that are due, as the command loop would when idle."
  (dolist (timer (append timer-list timer-idle-list))
    (when (and (timerp timer)
               (or (memq timer timer-idle-list)
                   (time-less-p (timer--time timer) nil)))
      (cancel-timer timer)
      (timer-event-handler timer))))

(defun vulcan-smoke-write (path &rest lines)
  (let ((file (expand-file-name path vulcan-smoke-vault)))
    (make-directory (file-name-directory file) t)
    (with-temp-file file
      (insert (mapconcat #'identity lines "\n") "\n"))))

(defun vulcan-smoke-run (&rest args)
  (with-temp-buffer
    (unless (eql 0 (apply #'call-process vulcan-smoke-binary nil t nil
                          "--root" vulcan-smoke-vault args))
      (error "vulcan %s: %s" (string-join args " ") (buffer-string)))))

(defun vulcan-smoke-file (path)
  (let ((file (expand-file-name path vulcan-smoke-vault)))
    (and (file-exists-p file)
         (with-temp-buffer (insert-file-contents file) (buffer-string)))))

(defun vulcan-smoke-line (n)
  (save-excursion
    (goto-char (point-min))
    (forward-line (1- n))
    (buffer-substring-no-properties (line-beginning-position) (line-end-position))))

(defun vulcan-smoke-overlays (kind)
  (seq-filter (lambda (overlay) (eq (overlay-get overlay 'vulcan) kind))
              (overlays-in (point-min) (point-max))))

(defun vulcan-smoke-overlay-text (kind)
  (mapconcat (lambda (overlay)
               (substring-no-properties
                (or (overlay-get overlay 'after-string) (overlay-get overlay 'before-string) "")))
             (vulcan-smoke-overlays kind) "|"))

(defun vulcan-smoke-visit (path)
  (find-file (expand-file-name path vulcan-smoke-vault))
  (vulcan-smoke-wait (lambda () (and (vulcan--server) vulcan-mode))))

(defun vulcan-smoke-visiting-p (path)
  (equal (and buffer-file-name (file-truename buffer-file-name))
         (file-truename (expand-file-name path vulcan-smoke-vault))))

(defun vulcan-smoke-main ()
  ;; Compile first, failing on warnings, so the package stays clean.
  (let* ((source (expand-file-name "vulcan.el" vulcan-smoke-root))
         (output (make-temp-file "vulcan" nil ".elc"))
         (byte-compile-dest-file-function (lambda (_) output))
         (byte-compile-error-on-warn t))
    (if (vulcan-smoke-check (byte-compile-file source) "the package byte-compiles without warnings")
        (load output nil t)
      (load source nil t)))
  (vulcan-setup)

  (vulcan-smoke-write "Home.md"
                      "---" "status: draft" "---" "# Home" ""
                      "Status: `= this.status`" ""
                      "```tasks" "not done" "```" ""
                      "- [ ] Water plants 🔁 every week 📅 2026-10-12" ""
                      "See [[Missing]] and [[Todo]].")
  (vulcan-smoke-write "Todo.md" "- [ ] Open item")
  (vulcan-smoke-write "Linker.md" "Back to [[Home]].")
  (vulcan-smoke-write "Sections.md" "# Sections" "" "## Part" "" "Inside")
  (vulcan-smoke-write ".vulcan/config.toml"
                      "[periodic.daily]" "folder = \"Journal\"" "format = \"YYYY-MM-DD\""
                      "[editor]" "code_lens = true")
  (vulcan-smoke-run "index" "init" "--no-import")
  (vulcan-smoke-run "index" "scan")

  (vulcan-smoke-check (not (vulcan--server)) "no server before visiting a note")
  (vulcan-smoke-visit "Home.md")
  (vulcan-smoke-check (vulcan--server) "the language server attaches to a vault note")
  (vulcan-smoke-check vulcan-mode "vulcan-mode is on in the note")
  (vulcan-smoke-check (equal (vulcan--server-vault-root (vulcan--server))
                             (file-name-as-directory (file-truename vulcan-smoke-vault)))
                      "the server serves the vault")
  (let ((legend (plist-get (plist-get (eglot--capabilities (vulcan--server)) :semanticTokensProvider)
                           :legend)))
    (vulcan-smoke-check (equal (seq-first (plist-get legend :tokenTypes)) "function")
                        "semantic tokens use standard types"))

  (vulcan-smoke-check (vulcan-smoke-wait (lambda () (vulcan-smoke-overlays 'render)))
                      "query results are drawn")
  (vulcan-smoke-check (string-match-p "draft" (vulcan-smoke-overlay-text 'render))
                      "the inline value is evaluated")
  (vulcan-smoke-check (string-match-p "Open item" (vulcan-smoke-overlay-text 'render))
                      "tasks block results appear below the block")
  (vulcan-smoke-check (vulcan-smoke-wait (lambda () (vulcan-smoke-overlays 'lens)))
                      "the backlink lens is drawn")
  (vulcan-smoke-check (string-match-p "1" (vulcan-smoke-overlay-text 'lens))
                      "the lens counts the backlink")
  (vulcan-render-toggle)
  (vulcan-smoke-check (null (vulcan-smoke-overlays 'render)) "toggling clears query results")
  (vulcan-render-toggle)
  (vulcan-smoke-check (vulcan-smoke-wait (lambda () (vulcan-smoke-overlays 'render)))
                      "toggling again redraws them")

  (vulcan-smoke-check (member "Home.md" (vulcan-cli-json '("ls"))) "the CLI wrapper lists notes")

  (let ((home (current-buffer)))
    (vulcan-doctor)
    (vulcan-smoke-check (with-current-buffer "*vulcan doctor*"
                          (string-match-p "Home.md:[0-9]+: \\[" (buffer-string)))
                        "doctor lists problems")
    (set-buffer home))

  (let ((xrefs nil))
    (cl-letf (((symbol-function 'xref-show-xrefs)
               (lambda (fetcher _) (setq xrefs (funcall fetcher)))))
      (vulcan-backlinks))
    (vulcan-smoke-check (and xrefs (string-match-p "Linker.md"
                                                   (xref-location-group (xref-item-location (car xrefs)))))
                        "backlinks lists the linking note"))

  (goto-char (point-min))
  (forward-line 11)
  (vulcan-toggle-task)
  (vulcan-smoke-check (vulcan-smoke-wait (lambda () (string-prefix-p "- [x]" (vulcan-smoke-line 13))))
                      "toggling completes the task in the buffer")
  (vulcan-smoke-check (equal (vulcan-smoke-line 12) "- [ ] Water plants 🔁 every week 📅 2026-10-19")
                      "completing a recurring task inserts its next occurrence")
  (vulcan-smoke-check (string-match-p "^- \\[ \\] Water plants .* 2026-10-12$" (vulcan-smoke-file "Home.md"))
                      "the file on disk is untouched")
  (save-buffer)

  ;; Rename a linked note: the closed note moves on disk, the open
  ;; buffer's link is rewritten through the editor.
  (goto-char (point-min))
  (search-forward "[[Todo")
  (backward-char 2)
  (eglot-rename "Chores")
  (vulcan-smoke-check (vulcan-smoke-wait (lambda () (vulcan-smoke-file "Chores.md")))
                      "renaming a link moves the note")
  (vulcan-smoke-check (vulcan-smoke-wait (lambda () (save-excursion
                                                      (goto-char (point-min))
                                                      (search-forward "[[Chores]]" nil t))))
                      "the open buffer's link is rewritten")
  (save-buffer)

  ;; Moving the open note: Eglot cannot rename files, so the package
  ;; closes it for the server, moves it, and visits the new path.
  (let ((old (current-buffer)))
    (vulcan-move "archive/Home.md")
    (vulcan-smoke-check (vulcan-smoke-visiting-p "archive/Home.md") "moving the open note re-points its buffer")
    (vulcan-smoke-check (not (buffer-live-p old)) "the old buffer is gone"))
  (vulcan-smoke-check (and (vulcan-smoke-file "archive/Home.md") (not (vulcan-smoke-file "Home.md")))
                      "the note moved on disk")
  (vulcan-smoke-check (string-match-p "\\[\\[archive/Home\\]\\]\\|\\[\\[Home\\]\\]" (vulcan-smoke-file "Linker.md"))
                      "links to the moved note still resolve")
  (vulcan-smoke-check (vulcan-smoke-wait (lambda () (and (vulcan--server) vulcan-mode)))
                      "the server manages the moved note")

  ;; The server re-points buffers of notes it moved on disk, from
  ;; `vulcan/indexChanged'.
  (let ((todo (find-file-noselect (expand-file-name "Sections.md" vulcan-smoke-vault))))
    (with-current-buffer todo
      (eglot--signal-textDocument/didClose)
      (let ((eglot-autoshutdown nil)) (eglot--managed-mode -1)))
    (rename-file (expand-file-name "Sections.md" vulcan-smoke-vault)
                 (expand-file-name "Parts.md" vulcan-smoke-vault))
    (eglot-handle-notification (vulcan--server) 'vulcan/indexChanged
                               :renames (vector (list :from "Sections.md" :to "Parts.md")))
    (vulcan-smoke-check (and (not (buffer-live-p todo))
                             (find-buffer-visiting (expand-file-name "Parts.md" vulcan-smoke-vault)))
                        "indexChanged renames re-point buffers")
    (rename-file (expand-file-name "Parts.md" vulcan-smoke-vault)
                 (expand-file-name "Sections.md" vulcan-smoke-vault))
    (kill-buffer (find-buffer-visiting (expand-file-name "Parts.md" vulcan-smoke-vault))))

  ;; A template's tp.file.cursor() places the cursor.
  (vulcan-smoke-write ".vulcan/templates/Todo.md" "- [ ] <% tp.file.cursor() %>")
  (let ((before (count-lines (point-min) (point-max))))
    (goto-char (point-min))
    (vulcan-insert-template "Todo")
    (vulcan-smoke-check (vulcan-smoke-wait (lambda () (> (count-lines (point-min) (point-max)) before)))
                        "the template is inserted")
    (vulcan-smoke-check (and (equal (buffer-substring-no-properties (line-beginning-position) (line-end-position))
                                    "- [ ] ")
                             (>= (current-column) 6))
                        "tp.file.cursor() places the cursor"))
  (save-buffer)

  (vulcan-capture "remember the milk")
  (vulcan-smoke-check (vulcan-smoke-wait (lambda () (string-match-p "remember the milk"
                                                                    (or (vulcan-smoke-file "Inbox.md") ""))))
                      "capture appends to the inbox note")

  (vulcan-daily "2026-10-13")
  (vulcan-smoke-check (vulcan-smoke-file "Journal/2026-10-13.md") "the periodic note is created")
  (vulcan-smoke-check (vulcan-smoke-visiting-p "Journal/2026-10-13.md") "the periodic note is visited")

  (vulcan-smoke-visit "Sections.md")
  (vulcan-smoke-check vulcan-mode "the server manages another note")
  (goto-char (point-min))
  (forward-line 2)
  (vulcan-extract t)
  (vulcan-smoke-check (and (vulcan-smoke-file "Part.md") (vulcan-smoke-visiting-p "Part.md"))
                      "extracting with a prefix creates and visits the new note")
  (vulcan-smoke-check (equal (with-current-buffer
                                 (find-buffer-visiting (expand-file-name "Sections.md" vulcan-smoke-vault))
                               (vulcan-smoke-line 3))
                             "[[Part]]")
                      "the section is replaced by a link")
  (save-some-buffers t)

  (let ((message-log-max t))
    (vulcan-scan t)
    (vulcan-smoke-check (with-current-buffer "*Messages*"
                          (string-match-p "added" (buffer-string)))
                        "a full scan reports its summary"))

  (let ((checks (vulcan-health-checks)))
    (vulcan-smoke-check (null (seq-filter (lambda (check) (eq (car check) 'error)) checks))
                        (format "health reports no errors: %S" checks))
    (vulcan-smoke-check (seq-some (lambda (check) (string-match-p "Custom protocol version 1" (cdr check)))
                                  checks)
                        "health finds the running server")))

(defun vulcan-smoke-finish ()
  (condition-case error
      (vulcan-smoke-main)
    (error
     (cl-incf vulcan-smoke-failures)
     (vulcan-smoke-log "FAIL %S" error)))
  (ignore-errors (eglot-shutdown-all))
  (delete-directory vulcan-smoke-vault t)
  (if (> vulcan-smoke-failures 0)
      (progn
        (vulcan-smoke-log "messages: %s" (with-current-buffer "*Messages*" (buffer-string)))
        (vulcan-smoke-log "%d check(s) failed" vulcan-smoke-failures)
        (kill-emacs 1))
    (vulcan-smoke-log "all checks passed")
    (kill-emacs 0)))

;; Emacs has no Markdown mode built in before markdown-ts-mode; stand in
;; for markdown-mode as users get it from the package of that name.
(unless (fboundp 'markdown-mode)
  (define-derived-mode markdown-mode text-mode "Markdown"))
(add-to-list 'auto-mode-alist '("\\.md\\'" . markdown-mode))
(setq make-backup-files nil
      create-lockfiles nil
      eglot-sync-connect t
      eglot-send-changes-idle-time 0)
(require 'eglot)
(add-to-list 'load-path vulcan-smoke-root)
(setq vulcan-binary vulcan-smoke-binary)
(vulcan-smoke-finish)

;;; smoke.el ends here
