;;; vulcan.el --- Vulcan vaults in Emacs, over Eglot  -*- lexical-binding: t; -*-

;; Package-Requires: ((emacs "29.1"))
;; Keywords: outlines, hypermedia, tools
;; URL: https://github.com/tionis/vulcan

;;; Commentary:

;; A thin Emacs layer over the `vulcan lsp' language server (through the
;; built-in Eglot) and `vulcan --output json'.  Vault semantics (links,
;; tasks, templates, periodic dates, frontmatter) live in Vulcan; this
;; package only registers the server for notes inside vaults, adds
;; `M-x vulcan-...' commands and pickers, draws `vulcan/render' results as
;; overlays, and keeps buffers on notes the server moves.
;;
;; Setup, after `vulcan editor emacs install':
;;
;;   (add-to-list 'load-path "~/.emacs.d/vulcan")
;;   (require 'vulcan)
;;   (vulcan-setup)
;;
;; See README.md for the commands and options.

;;; Code:

(require 'cl-lib)
(require 'eglot)
(require 'jsonrpc)
(require 'project)
(require 'seq)
(require 'subr-x)
(require 'xref)

(declare-function eglot--TextDocumentIdentifier "eglot")
(declare-function eglot--pos-to-lsp-position "eglot")
(declare-function eglot--lsp-position-to-point "eglot")
(declare-function eglot--signal-textDocument/didChange "eglot")
(declare-function eglot--signal-textDocument/didClose "eglot")
(declare-function eglot--capabilities "eglot")
(declare-function eglot--managed-mode "eglot")
(declare-function eglot--maybe-activate-editing-mode "eglot")
(declare-function eglot--project "eglot")
(declare-function make-term "term")
(declare-function term-char-mode "term")
(declare-function term-mode "term")
(defvar eglot-lsp-context)
(defvar eglot-autoshutdown)
(defvar eglot-confirm-server-edits)
(defvar eglot-confirm-server-initiated-edits)

;;;; Options

(defgroup vulcan nil
  "Vulcan vaults over the `vulcan lsp' language server."
  :group 'tools
  :prefix "vulcan-")

(defcustom vulcan-binary "vulcan"
  "The `vulcan' executable."
  :type 'string)

(defcustom vulcan-root-markers '(".vulcan" ".vulcan.toml" ".obsidian")
  "Entries whose presence in a folder makes it a vault root."
  :type '(repeat string))

(defcustom vulcan-major-modes '(markdown-mode gfm-mode markdown-ts-mode)
  "Major modes (and their derivatives) of notes the server manages."
  :type '(repeat symbol))

(defcustom vulcan-auto-start t
  "Non-nil to start the server when a note inside a vault is visited."
  :type 'boolean)

(defcustom vulcan-initialization-options nil
  "Extra `initializationOptions' for the server, as a plist.
For example (:watcher \"client\" :dataviewJs \"off\" :liveSessions
:json-false).  The package sends :semanticTokenLegend \"standard\"
unless this sets it, since Emacs has no custom token types."
  :type 'plist)

(defcustom vulcan-render-enabled t
  "Non-nil to draw query results (`vulcan/render') beside their source."
  :type 'boolean)

(defcustom vulcan-render-sources
  '("inline" "dataview" "dataviewjs" "tasks" "base" "numerals" "metabind" "notice")
  "Which kinds of query results to draw."
  :type '(repeat string))

(defcustom vulcan-render-max-lines 30
  "Block results longer than this many lines are cut short."
  :type 'natnum)

(defcustom vulcan-render-delay 0.5
  "Seconds of idle time after an edit before query results are redrawn."
  :type 'number)

(defcustom vulcan-backlink-lens t
  "Non-nil to show the server's backlink count above a note.
Eglot draws no code lenses, so the package draws Vulcan's itself."
  :type 'boolean)

(defcustom vulcan-keymap-prefix "C-c v"
  "Prefix for `vulcan-command-map' in vault notes, or nil for none."
  :type '(choice (const :tag "None" nil) string))

(defface vulcan-render-face '((t :inherit shadow))
  "Face for query results drawn beside their source.")

(defface vulcan-lens-face '((t :inherit shadow))
  "Face for the backlink count above a note.")

(defconst vulcan-protocol-version 1
  "The `experimental.vulcan.protocolVersion' this package speaks.")

(defconst vulcan--directory
  (file-name-directory (or load-file-name buffer-file-name default-directory))
  "Where this package was loaded from.")

;;;; Vaults and the server

(defun vulcan-vault-root (&optional directory)
  "The vault folder holding DIRECTORY (default: `default-directory'), or nil."
  (when-let ((root (locate-dominating-file
                    (or directory default-directory)
                    (lambda (dir)
                      (and (file-directory-p dir)
                           (seq-some (lambda (marker)
                                       (file-exists-p (expand-file-name marker dir)))
                                     vulcan-root-markers))))))
    (file-name-as-directory (expand-file-name root))))

(defun vulcan--note-mode-p ()
  "Whether the current buffer's major mode is one of `vulcan-major-modes'."
  (seq-some (lambda (mode) (provided-mode-derived-p major-mode mode))
            vulcan-major-modes))

(defun vulcan--project-find (directory)
  "A `project-find-functions' member: the vault as Eglot's project.
Only answers for Eglot (`eglot-lsp-context') in notes, so other
project commands keep their own idea of the project."
  (when (and (bound-and-true-p eglot-lsp-context) (vulcan--note-mode-p))
    (when-let ((root (vulcan-vault-root directory)))
      (cons 'vulcan root))))

(cl-defmethod project-root ((project (head vulcan)))
  "The vault root of PROJECT."
  (cdr project))

(defclass vulcan-eglot-server (eglot-lsp-server) ()
  :documentation "An Eglot connection to `vulcan lsp'.")

(cl-defmethod eglot-initialization-options ((_server vulcan-eglot-server))
  "Send `vulcan-initialization-options', with the standard token legend."
  (let ((options (copy-sequence vulcan-initialization-options)))
    (unless (plist-member options :semanticTokenLegend)
      (setq options (plist-put options :semanticTokenLegend "standard")))
    options))

;; Edits the server sends are ones the user asked for (a command, a rename
;; it answered first, a live session's merge), so apply them without
;; Eglot's confirmation prompt.
(cl-defmethod eglot-handle-request :around
  ((_server vulcan-eglot-server) (_method (eql workspace/applyEdit)) &rest _)
  "Apply the server's edits without asking."
  ;; Emacs 29 names the option `eglot-confirm-server-initiated-edits';
  ;; Emacs 30 keeps that as an obsolete alias.
  (with-no-warnings
    (let ((eglot-confirm-server-edits nil)
          (eglot-confirm-server-initiated-edits nil))
      (cl-call-next-method))))

(defvar vulcan--eglot-entry nil
  "The entry `vulcan-setup' added to `eglot-server-programs'.")

(defun vulcan--modes-match-p (modes)
  "Whether an `eglot-server-programs' key MODES covers the current buffer."
  (let ((specs (if (or (symbolp modes) (keywordp (cadr modes))) (list modes) modes)))
    (seq-some (lambda (spec)
                (provided-mode-derived-p major-mode (if (consp spec) (car spec) spec)))
              specs)))

(defun vulcan--contact (interactive &optional project)
  "Eglot's contact for the current buffer: `vulcan lsp' inside vaults.
Outside a vault, the next `eglot-server-programs' entry for the mode
answers (with INTERACTIVE and PROJECT), so another Markdown server
keeps working there."
  (if (vulcan-vault-root)
      (list 'vulcan-eglot-server vulcan-binary "lsp")
    (let ((project (or project (let ((eglot-lsp-context t)) (project-current)))))
      (cl-loop for (modes . contact) in (cdr (memq vulcan--eglot-entry eglot-server-programs))
               when (vulcan--modes-match-p modes)
               return (if (functionp contact)
                          (if (eql (cdr (func-arity contact)) 1)
                              (funcall contact interactive)
                            (funcall contact interactive project))
                        contact)))))

(defun vulcan--server ()
  "The Vulcan server managing the current buffer, or nil."
  (let ((server (eglot-current-server)))
    (and (cl-typep server 'vulcan-eglot-server) server)))

(defun vulcan--server-or-lose ()
  "The Vulcan server managing the current buffer, or a `user-error'."
  (or (vulcan--server)
      (user-error "No Vulcan language server manages this buffer; open a note inside a vault")))

(defun vulcan--capability (server &rest keys)
  "The value under KEYS in SERVER's `experimental.vulcan' capability."
  (let ((value (plist-get (plist-get (eglot--capabilities server) :experimental) :vulcan)))
    (dolist (key keys value)
      (setq value (and (listp value) (plist-get value key))))))

(defun vulcan--server-vault-root (server)
  "The vault root SERVER serves, as a directory name."
  (file-name-as-directory
   (or (vulcan--capability server :vault :root)
       (project-root (eglot--project server)))))

(defun vulcan-root ()
  "The vault root of the current buffer: its server's, else the nearest."
  (if-let ((server (vulcan--server)))
      (vulcan--server-vault-root server)
    (or (vulcan-vault-root) (file-name-as-directory default-directory))))

(defun vulcan--uri-to-path (uri)
  "The file name of URI (`eglot-uri-to-path' is Emacs 30's name)."
  (if (fboundp 'eglot-uri-to-path)
      (funcall #'eglot-uri-to-path uri)
    (with-no-warnings (eglot--uri-to-path uri))))

(defun vulcan--uri ()
  "The current buffer's document URI."
  (plist-get (eglot--TextDocumentIdentifier) :uri))

(defun vulcan--error-message (error)
  "The message of a `jsonrpc-error' ERROR."
  (let ((data (cdr error)))
    (or (seq-some (lambda (item)
                    (and (consp item) (listp (cdr-safe item))
                         (alist-get 'jsonrpc-error-message item)))
                  data)
        (alist-get 'jsonrpc-error-message data)
        (error-message-string error))))

(defun vulcan-request (method params)
  "Send METHOD with PARAMS to the current buffer's server; return the result."
  (let ((server (vulcan--server-or-lose)))
    (eglot--signal-textDocument/didChange)
    (condition-case error
        (jsonrpc-request server method params)
      (jsonrpc-error (user-error "Vulcan: %s" (vulcan--error-message error))))))

(defun vulcan-execute (command argument)
  "Run the server command COMMAND with ARGUMENT (a plist); return its result."
  (vulcan-request :workspace/executeCommand
                  (list :command command :arguments (vector argument))))

;;;; The command line

(defun vulcan--decode (text)
  "JSON TEXT as a list of values: one document, or one per line."
  (let ((parse (lambda (string)
                 (json-parse-string string :object-type 'plist :array-type 'list
                                    :null-object nil :false-object nil))))
    (condition-case nil
        (let ((value (funcall parse text)))
          (if (and (listp value) (not (keywordp (car value)))) value (list value)))
      (json-parse-error
       (delq nil (mapcar (lambda (line)
                           (condition-case nil (funcall parse line)
                             (json-parse-error nil)))
                         (split-string text "\n" t)))))))

(defun vulcan-cli-json (args &optional root)
  "Run `vulcan --root ROOT --output json ARGS...'; return the decoded values.
ROOT defaults to the current buffer's vault.  Signals a `user-error'
with the command's message when it fails."
  (let* ((root (or root (vulcan-root)))
         (default-directory root)
         (stderr (make-temp-file "vulcan-stderr")))
    (unwind-protect
        (with-temp-buffer
          (let ((status (apply #'call-process vulcan-binary nil (list t stderr) nil
                               "--root" (directory-file-name root) "--output" "json" args)))
            (if (eql status 0)
                (vulcan--decode (buffer-string))
              (user-error "Vulcan %s: %s" (car args)
                          (string-trim
                           (let ((message (with-temp-buffer
                                            (insert-file-contents stderr)
                                            (buffer-string))))
                             (if (string-empty-p (string-trim message))
                                 (buffer-string)
                               message)))))))
      (delete-file stderr))))

;;;; Opening notes

(defun vulcan--open (root path &optional line)
  "Visit vault PATH under ROOT, at 1-based LINE when given."
  (find-file (expand-file-name path root))
  (when (and line (> line 0))
    (goto-char (point-min))
    (forward-line (1- line))))

(defun vulcan--repoint (from to)
  "Move the buffer visiting FROM to TO, after the note moved on disk.
Eglot cannot rename a file through a workspace edit, so a note moves
on disk while its buffer still names the old path; saving it would
bring the old file back.  An unmodified buffer is replaced by one
visiting TO in every window that shows it; a modified one is
renamed, keeping its changes for the user to save."
  (when-let ((buffer (find-buffer-visiting from)))
    (when (and (not (file-exists-p from)) (file-exists-p to))
      (if (buffer-modified-p buffer)
          (with-current-buffer buffer
            (set-visited-file-name to t))
        (let* ((point (with-current-buffer buffer (point)))
               (current (eq buffer (current-buffer)))
               (windows (get-buffer-window-list buffer nil t))
               (new (find-file-noselect to)))
          (with-current-buffer new (goto-char point))
          (dolist (window windows)
            (let ((start (window-start window)))
              (set-window-buffer window new)
              (set-window-start window start t)
              (set-window-point window point)))
          (kill-buffer buffer)
          (when current (set-buffer new)))))))

;;;; Query results

(defvar-local vulcan--render-timer nil)
(defvar-local vulcan--render-off nil
  "Non-nil when `vulcan-render-toggle' turned results off here.")

(defun vulcan--line-end (line)
  "Position of the end of 0-based LINE, clamped to the buffer."
  (save-excursion
    (goto-char (point-min))
    (forward-line (max 0 line))
    (line-end-position)))

(defun vulcan--clear (kind)
  "Remove this buffer's overlays of KIND."
  (remove-overlays (point-min) (point-max) 'vulcan kind))

(defun vulcan--overlay (position kind property string)
  "Put STRING as PROPERTY (`after-string' or `before-string') at POSITION."
  (let ((overlay (make-overlay position position nil t nil)))
    (overlay-put overlay 'vulcan kind)
    (overlay-put overlay property string)
    overlay))

(defun vulcan--draw-regions (regions)
  "Draw `vulcan/render' REGIONS in the current buffer, replacing older ones."
  (vulcan--clear 'render)
  (seq-doseq (region regions)
    (when (member (plist-get region :source) vulcan-render-sources)
      (let ((markdown (or (plist-get region :markdown) ""))
            (range (plist-get region :range)))
        (if (equal (plist-get region :kind) "inline")
            (vulcan--overlay
             (vulcan--line-end (plist-get (plist-get range :start) :line))
             'render 'after-string
             (propertize (concat " → " (replace-regexp-in-string "\n" " " markdown))
                         'face 'vulcan-render-face))
          (let* ((lines (split-string (string-trim markdown) "\n"))
                 (hidden (- (length lines) vulcan-render-max-lines))
                 (end (plist-get range :end))
                 ;; An end at column 0 belongs to the line after the block.
                 (last (if (eql (plist-get end :character) 0)
                           (1- (plist-get end :line))
                         (plist-get end :line))))
            (when (> hidden 0)
              (setq lines (append (seq-take lines vulcan-render-max-lines)
                                  (list (format "… %d more line%s"
                                                hidden (if (= hidden 1) "" "s"))))))
            (vulcan--overlay
             (vulcan--line-end last) 'render 'after-string
             (propertize (mapconcat (lambda (line) (concat "\n│ " line)) lines "")
                         'face 'vulcan-render-face))))))))

(defvar vulcan-lens-map
  (let ((map (make-sparse-keymap)))
    (define-key map [mouse-1] #'vulcan-backlinks)
    map)
  "Keymap on the backlink count.")

(defun vulcan--draw-lenses (lenses)
  "Draw code LENSES (the backlink count) above their lines."
  (vulcan--clear 'lens)
  (seq-doseq (lens lenses)
    (when-let ((title (plist-get (plist-get lens :command) :title)))
      (let ((line (plist-get (plist-get (plist-get lens :range) :start) :line)))
        (vulcan--overlay
         (save-excursion (goto-char (point-min)) (forward-line line) (point))
         'lens 'before-string
         (concat (propertize title 'face 'vulcan-lens-face 'mouse-face 'highlight
                             'keymap vulcan-lens-map
                             'help-echo "mouse-1: list the backlinks")
                 "\n"))))))

(defun vulcan-render-refresh ()
  "Ask the server for this buffer's query results and backlink lens."
  (interactive)
  (when-let ((server (and (bound-and-true-p vulcan-mode) (vulcan--server))))
    (let ((buffer (current-buffer))
          (document (list :textDocument (eglot--TextDocumentIdentifier))))
      (eglot--signal-textDocument/didChange)
      (if (or vulcan--render-off (not vulcan-render-enabled))
          (vulcan--clear 'render)
        (jsonrpc-async-request
         server :vulcan/render document
         :success-fn (lambda (result)
                       (when (buffer-live-p buffer)
                         (with-current-buffer buffer
                           (unless vulcan--render-off
                             (vulcan--draw-regions (plist-get result :regions))))))
         :error-fn #'ignore :timeout-fn #'ignore))
      (if (not (and vulcan-backlink-lens
                    (plist-get (eglot--capabilities server) :codeLensProvider)))
          (vulcan--clear 'lens)
        (jsonrpc-async-request
         server :textDocument/codeLens document
         :success-fn (lambda (lenses)
                       (when (buffer-live-p buffer)
                         (with-current-buffer buffer
                           (vulcan--draw-lenses lenses))))
         :error-fn #'ignore :timeout-fn #'ignore)))))

(defun vulcan--schedule-refresh (&rest _)
  "Redraw query results once the user pauses."
  (when (timerp vulcan--render-timer)
    (cancel-timer vulcan--render-timer))
  (let ((buffer (current-buffer)))
    (setq vulcan--render-timer
          (run-with-idle-timer vulcan-render-delay nil
                               (lambda ()
                                 (when (buffer-live-p buffer)
                                   (with-current-buffer buffer
                                     (setq vulcan--render-timer nil)
                                     (vulcan-render-refresh))))))))

(defun vulcan-render-toggle ()
  "Turn query results on or off for this buffer."
  (interactive)
  (setq vulcan--render-off (not vulcan--render-off))
  (vulcan-render-refresh)
  (message "Vulcan: query results %s" (if vulcan--render-off "off" "on")))

(defun vulcan--server-buffers (server)
  "Buffers in `vulcan-mode' that SERVER manages."
  (seq-filter (lambda (buffer)
                (with-current-buffer buffer
                  (and (bound-and-true-p vulcan-mode) (eq (vulcan--server) server))))
              (buffer-list)))

;;;; Notifications

(cl-defmethod eglot-handle-notification
  ((server vulcan-eglot-server) (_method (eql vulcan/indexChanged)) &key renames &allow-other-keys)
  "Re-point buffers of notes SERVER moved (RENAMES), then redraw results."
  (let ((root (vulcan--server-vault-root server)))
    (seq-doseq (move renames)
      (vulcan--repoint (expand-file-name (plist-get move :from) root)
                       (expand-file-name (plist-get move :to) root))))
  (dolist (buffer (vulcan--server-buffers server))
    (with-current-buffer buffer
      (vulcan-render-refresh))))

(defvar-local vulcan-live-state nil
  "The buffer's live session state, from `vulcan/liveSession'.")

(cl-defmethod eglot-handle-notification
  ((_server vulcan-eglot-server) (_method (eql vulcan/liveSession))
   &key uri state remoteUrl message &allow-other-keys)
  "Record a live session's STATE for the buffer of URI."
  (when-let ((buffer (find-buffer-visiting (vulcan--uri-to-path uri))))
    (with-current-buffer buffer
      (setq vulcan-live-state (unless (equal state "stopped") state))
      (force-mode-line-update)))
  (if message
      (message "Vulcan live session %s: %s" state message)
    (message "Vulcan live session %s%s" state (if remoteUrl (format " (%s)" remoteUrl) ""))))

;;;; Client-side commands

(defun vulcan--metabind-set (argument)
  "Ask for a Meta Bind input's value, then set it (ARGUMENT from the server)."
  (let* ((current (plist-get argument :current))
         (default (cond ((null current) "")
                        ((vectorp current) (mapconcat (lambda (v) (format "%s" v)) current ", "))
                        ((stringp current) current)
                        (t (format "%s" current))))
         (value (read-string (format "%s (%s): " (plist-get argument :target)
                                     (plist-get argument :inputType))
                             default))
         (request (copy-sequence argument)))
    (unless (and (string-empty-p value) (not (string-empty-p default)))
      (cl-remf request :current)
      (vulcan-execute "vulcan.metabind.set" (plist-put request :value value)))))

(defun vulcan--client-command (command arguments)
  "Run COMMAND here when the client implements it; non-nil if it did.
ARGUMENTS are the command's arguments."
  (pcase (format "%s" command)
    ("vulcan.showBacklinks" (vulcan-backlinks) t)
    ("vulcan.metabind.set" (vulcan--metabind-set (seq-first arguments)) t)))

(if (cl-generic-p 'eglot-execute)
    (cl-defmethod eglot-execute ((_server vulcan-eglot-server) action)
      "Run client-side commands in ACTION here, the rest on the server."
      (let ((command (plist-get action :command)))
        (unless (and (stringp command)
                     (vulcan--client-command command (plist-get action :arguments)))
          (cl-call-next-method))))
  ;; Emacs 29's Eglot runs code-action commands through this generic.
  (with-no-warnings
    (cl-defmethod eglot-execute-command ((_server vulcan-eglot-server) command arguments)
      "Run client-side COMMAND here, the rest (with ARGUMENTS) on the server."
      (unless (vulcan--client-command command arguments)
        (cl-call-next-method)))))

;;;; Pickers

(defun vulcan--pick (prompt candidates)
  "Pick one of CANDIDATES (an alist of label and value) with PROMPT."
  (unless candidates
    (user-error "Vulcan: %s: nothing to pick" (string-trim-right prompt ": *")))
  (let* ((seen (make-hash-table :test #'equal))
         (unique (mapcar (lambda (candidate)
                           (let* ((label (car candidate))
                                  (count (puthash label (1+ (gethash label seen 0)) seen)))
                             (cons (if (> count 1) (format "%s <%d>" label count) label)
                                   (cdr candidate))))
                         candidates))
         (choice (completing-read prompt unique nil t)))
    (cdr (assoc choice unique))))

;;;###autoload
(defun vulcan-notes (&optional tag)
  "Pick a note and visit it; only notes with TAG when given."
  (interactive)
  (let* ((root (vulcan-root))
         (paths (seq-filter #'stringp
                            (vulcan-cli-json (if tag (list "ls" "--tag" tag) (list "ls")) root)))
         (path (vulcan--pick (if tag (format "Note tagged #%s: " tag) "Note: ")
                             (mapcar (lambda (path) (cons path path)) paths))))
    (vulcan--open root path)))

;;;###autoload
(defun vulcan-search (query)
  "Search the vault for QUERY, pick a hit, and visit it."
  (interactive (list (read-string "Search vault: ")))
  (when (string-empty-p query)
    (user-error "Vulcan: empty query"))
  (let* ((root (vulcan-root))
         (hits (vulcan-cli-json (list "search" query) root))
         (hit (vulcan--pick
               (format "Search %s: " query)
               (mapcar (lambda (hit)
                         (cons (format "%s  %s" (plist-get hit :document_path)
                                       (replace-regexp-in-string
                                        "[ \t\n]+" " " (or (plist-get hit :snippet) "")))
                               hit))
                       hits)))
         (span (car (plist-get hit :line_spans))))
    (vulcan--open root (plist-get hit :document_path) (plist-get span :start_line))))

;;;###autoload
(defun vulcan-tags ()
  "Pick a tag, then a note with it."
  (interactive)
  (let ((tags (vulcan-cli-json (list "tags"))))
    (vulcan-notes
     (vulcan--pick "Tag: "
                   (mapcar (lambda (tag)
                             (cons (format "#%s (%s)" (plist-get tag :tag) (plist-get tag :count))
                                   (plist-get tag :tag)))
                           tags)))))

;;;###autoload
(defun vulcan-backlinks ()
  "List the notes that link to this one."
  (interactive)
  (let* ((root (vulcan-root))
         (report (vulcan-request :vulcan/backlinks
                                 (list :textDocument (eglot--TextDocumentIdentifier))))
         (items (seq-map
                 (lambda (backlink)
                   (let ((context (plist-get backlink :context)))
                     (xref-make (or (plist-get context :text) (plist-get backlink :raw_text))
                                (xref-make-file-location
                                 (expand-file-name (plist-get backlink :source_path) root)
                                 (or (plist-get context :line) 1)
                                 (max 0 (1- (or (plist-get context :column) 1)))))))
                 (plist-get report :backlinks))))
    (if (null items)
        (message "Vulcan: no backlinks to %s" (plist-get report :note_path))
      (xref-show-xrefs (lambda () items) nil))))

;;;; Commands

;;;###autoload
(defun vulcan-periodic (period &optional date)
  "Visit the PERIOD note (daily, weekly, monthly) for DATE, creating it.
Interactively, a prefix argument asks for the date (default today)."
  (interactive
   (list (completing-read "Period: " '("daily" "weekly" "monthly") nil nil nil nil "daily")
         (and current-prefix-arg (read-string "Date (YYYY-MM-DD, today, -1, ...): "))))
  (let* ((root (vulcan-root))
         (argument (list :period period :uri (vulcan--uri))))
    (when (and date (not (string-empty-p date)))
      (setq argument (plist-put argument :date date)))
    (when-let ((path (plist-get (plist-get (vulcan-execute "vulcan.periodic.open" argument)
                                           :report)
                                :path)))
      (vulcan--open root path))))

;;;###autoload
(defun vulcan-daily (&optional date)
  "Visit the daily note for DATE (with a prefix argument, ask)."
  (interactive (list (and current-prefix-arg (read-string "Date: "))))
  (vulcan-periodic "daily" date))

;;;###autoload
(defun vulcan-weekly (&optional date)
  "Visit the weekly note for DATE (with a prefix argument, ask)."
  (interactive (list (and current-prefix-arg (read-string "Date: "))))
  (vulcan-periodic "weekly" date))

;;;###autoload
(defun vulcan-monthly (&optional date)
  "Visit the monthly note for DATE (with a prefix argument, ask)."
  (interactive (list (and current-prefix-arg (read-string "Date: "))))
  (vulcan-periodic "monthly" date))

(defun vulcan-insert-template (name)
  "Insert the template NAME at point."
  (interactive
   (list (vulcan--pick "Insert template: "
                       (mapcar (lambda (template)
                                 (cons (plist-get template :name) (plist-get template :name)))
                               (plist-get (car (vulcan-cli-json (list "template" "list")))
                                          :templates)))))
  (let* ((buffer (current-buffer))
         (result (vulcan-execute "vulcan.template.insert"
                                 (list :path (vulcan--uri) :template name
                                       :position (eglot--pos-to-lsp-position))))
         (cursor (plist-get (plist-get result :report) :cursor)))
    ;; Where the template called `tp.file.cursor()'.
    (when (and cursor (eq buffer (current-buffer)))
      (goto-char (eglot--lsp-position-to-point cursor)))))

(defun vulcan-toggle-task ()
  "Complete or reopen the task on the current line."
  (interactive)
  (vulcan-execute "vulcan.task.toggle"
                  (list :path (vulcan--uri) :line (1- (line-number-at-pos)))))

;;;###autoload
(defun vulcan-capture (text)
  "Append TEXT to the configured inbox note.
Interactively, the active region, else text read in the minibuffer."
  (interactive
   (list (if (use-region-p)
             (buffer-substring-no-properties (region-beginning) (region-end))
           (read-string "Capture: "))))
  (when (string-empty-p (string-trim text))
    (user-error "Vulcan: nothing to capture"))
  (let* ((argument (list :text text))
         (argument (if (vulcan--server) (plist-put argument :uri (vulcan--uri)) argument))
         (path (if (vulcan--server)
                   (plist-get (plist-get (vulcan-execute "vulcan.capture" argument) :report) :path)
                 (vulcan-cli-json (list "inbox" text))
                 nil)))
    (message "Vulcan: captured%s" (if path (format " to %s" path) ""))))

(defun vulcan-move (destination)
  "Move this note to DESTINATION (a vault path), rewriting every link.
Eglot cannot rename an open file, so the note is saved and closed for
the server, moved, and visited at its new path."
  (interactive
   (list (let* ((root (vulcan-root))
                (file (buffer-file-name)))
           (read-string "Move note to: "
                        (if (and file (string-prefix-p root file))
                            (substring file (length root))
                          file)))))
  (let* ((server (vulcan--server-or-lose))
         (root (vulcan--server-vault-root server))
         (from (buffer-file-name))
         (uri (vulcan--uri))
         (to (expand-file-name destination root)))
    (when (buffer-modified-p)
      (save-buffer))
    ;; Leaving managed mode does not close the document for the server.
    (eglot--signal-textDocument/didClose)
    (let ((eglot-autoshutdown nil))
      (eglot--managed-mode -1))
    (condition-case error
        (jsonrpc-request server :workspace/executeCommand
                         (list :command "vulcan.note.move"
                               :arguments (vector (list :from uri :to destination))))
      (jsonrpc-error
       (eglot--maybe-activate-editing-mode)
       (user-error "Vulcan: %s" (vulcan--error-message error))))
    ;; `vulcan/indexChanged' may have re-pointed the buffer already, from
    ;; the process filter while the request waited; either way, continue
    ;; in the note's new buffer.
    (vulcan--repoint from to)
    (when-let ((buffer (find-buffer-visiting to)))
      (unless (get-buffer-window buffer)
        (switch-to-buffer buffer))
      (set-buffer buffer))))

(defun vulcan-extract (&optional open)
  "Extract the section of the heading on this line into a new note.
The section is replaced by a link; with OPEN (a prefix argument),
visit the new note."
  (interactive "P")
  (let* ((root (vulcan-root))
         (destination (plist-get
                       (plist-get (vulcan-execute
                                   "vulcan.section.extract"
                                   (list :path (vulcan--uri)
                                         :position (list :line (1- (line-number-at-pos))
                                                         :character 0)))
                                  :report)
                       :destination)))
    (when destination
      (if open
          (vulcan--open root destination)
        (message "Vulcan: extracted to %s" destination)))))

(defun vulcan-scan (&optional full)
  "Rescan the vault; with FULL (a prefix argument), rebuild the index."
  (interactive "P")
  (let ((summary (plist-get (vulcan-execute "vulcan.scan" (list :full (if full t :json-false)))
                            :summary)))
    (when summary
      (message "Vulcan: %s added, %s updated, %s deleted"
               (plist-get summary :added) (plist-get summary :updated)
               (plist-get summary :deleted)))))

(defun vulcan-status ()
  "Show the server's cache and watcher state."
  (interactive)
  (let ((status (vulcan-request :vulcan/status
                                (list :textDocument (eglot--TextDocumentIdentifier)))))
    (message "Vulcan: %s, cache %s, watcher %s"
             (or (plist-get status :vault) (vulcan-root))
             (plist-get status :cache) (plist-get status :watcher))))

;;;###autoload
(defun vulcan-doctor ()
  "List `vulcan doctor' problems in a buffer `next-error' can walk."
  (interactive)
  (let* ((root (vulcan-root))
         (report (car (vulcan-cli-json (list "doctor") root)))
         (entries nil))
    (cl-loop for (kind issues) on report by #'cddr
             unless (eq kind :summary)
             do (dolist (issue (and (listp issues) issues))
                  (when (and (listp issue) (stringp (plist-get issue :document_path)))
                    (push (format "%s:%s: [%s] %s" (plist-get issue :document_path)
                                  (or (plist-get issue :line) 1)
                                  (substring (symbol-name kind) 1)
                                  (or (plist-get issue :message) ""))
                          entries))))
    (if (null entries)
        (message "Vulcan doctor: no problems")
      (with-current-buffer (get-buffer-create "*vulcan doctor*")
        (let ((inhibit-read-only t))
          (erase-buffer)
          (setq default-directory root)
          (insert (format "vulcan doctor in %s\n\n" root))
          (insert (mapconcat #'identity (sort entries #'string<) "\n") "\n"))
        (grep-mode)
        (goto-char (point-min))
        (display-buffer (current-buffer))))))

(defun vulcan--terminal (&rest args)
  "Run `vulcan ARGS...' in a terminal buffer."
  (require 'term)
  (let ((buffer (apply #'make-term "vulcan" vulcan-binary nil
                       "--root" (directory-file-name (vulcan-root)) args)))
    (with-current-buffer buffer
      (term-mode)
      (term-char-mode))
    (pop-to-buffer buffer)))

;;;###autoload
(defun vulcan-browse ()
  "Open Vulcan's browse TUI in a terminal buffer."
  (interactive)
  (vulcan--terminal "browse"))

(defun vulcan-bases (file)
  "Open the Bases TUI on FILE in a terminal buffer."
  (interactive (list (read-file-name "Base: " nil (buffer-file-name) t)))
  (vulcan--terminal "bases" "tui" (expand-file-name file)))

(defun vulcan-kanban (file)
  "Open the Kanban board in FILE in a terminal buffer."
  (interactive (list (read-file-name "Board: " nil (buffer-file-name) t)))
  (vulcan--terminal "kanban" "show" (expand-file-name file)))

(defun vulcan-live-start ()
  "Start a live session on this note (it needs a live binding)."
  (interactive)
  (vulcan-execute "vulcan.live.start" (list :uri (vulcan--uri))))

(defun vulcan-live-stop ()
  "Stop this note's live session, keeping the buffer's text."
  (interactive)
  (vulcan-execute "vulcan.live.stop" (list :uri (vulcan--uri)))
  (setq vulcan-live-state nil))

;;;; Health

(defun vulcan-health-checks ()
  "The setup checks, as a list of (LEVEL . MESSAGE).
LEVEL is one of `ok', `warn', `error', or `info'."
  (let ((checks nil))
    (cl-flet ((add (level message) (push (cons level message) checks)))
      (if (version<= "29.1" emacs-version)
          (add 'ok (format "Emacs %s with Eglot" emacs-version))
        (add 'error "Emacs 29.1 or newer is required (Eglot)"))
      (catch 'done
        (unless (executable-find vulcan-binary)
          (add 'error (format "`%s' is not executable; install Vulcan or set `vulcan-binary'"
                              vulcan-binary))
          (throw 'done nil))
        (add 'ok (format "`%s' found: %s" vulcan-binary
                         (string-trim (shell-command-to-string
                                       (concat (shell-quote-argument vulcan-binary) " --version")))))
        (push (vulcan--install-check) checks)
        (unless (memq #'vulcan--project-find project-find-functions)
          (add 'warn "`vulcan-setup' has not run; add it to your init file"))
        (let ((server (vulcan--server)))
          (unless server
            (add 'warn "No Vulcan language server manages this buffer; visit a note inside a vault (a folder with .vulcan/, .vulcan.toml, or .obsidian/)")
            (throw 'done nil))
          (add 'ok (format "Language server attached (vault %s)" (vulcan--server-vault-root server)))
          (let ((advertised (vulcan--capability server :protocolVersion)))
            (if (eql advertised vulcan-protocol-version)
                (add 'ok (format "Custom protocol version %s" advertised))
              (add 'error (format "Server speaks protocol %s; this package expects %s. Update vulcan.el and the binary together"
                                  advertised vulcan-protocol-version))))
          (condition-case nil
              (let ((status (vulcan-request :vulcan/status
                                            (list :textDocument (eglot--TextDocumentIdentifier)))))
                (add (if (equal (plist-get status :cache) "fresh") 'ok 'warn)
                     (format "Cache %s, watcher %s"
                             (plist-get status :cache) (plist-get status :watcher))))
            (error (add 'warn "vulcan/status did not answer"))))))
    (nreverse checks)))

(defun vulcan--install-check ()
  "Whether this copy of the package is the one the binary bundles."
  (let* ((output (with-temp-buffer
                   (list (call-process vulcan-binary nil (list t nil) nil "--output" "json"
                                       "editor" "emacs" "status" "--dir"
                                       (directory-file-name vulcan--directory))
                         (buffer-string))))
         (status (and (eql (car output) 0)
                      (ignore-errors (car (vulcan--decode (cadr output))))))
         (state (plist-get status :state)))
    (pcase state
      ("current" (cons 'ok (format "Package matches the binary (%s)" (plist-get status :version))))
      ("outdated" (cons 'warn (format "Package was installed from Vulcan %s; the binary bundles %s. Run `vulcan editor emacs install' and restart Emacs"
                                      (plist-get status :installed_version)
                                      (plist-get status :version))))
      ("modified" (cons 'warn (format "Package files changed since install: %s. Run `vulcan editor emacs install --force' to restore them"
                                      (string-join (plist-get status :modified_files) ", "))))
      ((pred null) (cons 'info "Could not compare this package with the binary (`vulcan editor emacs status' failed)"))
      (_ (cons 'info (format "Package loaded from %s (not installed by `vulcan editor emacs install')"
                             vulcan--directory))))))

;;;###autoload
(defun vulcan-health ()
  "Check the setup and show the report."
  (interactive)
  (let ((checks (vulcan-health-checks)))
    (with-current-buffer (get-buffer-create "*vulcan health*")
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert "vulcan.el health\n\n")
        (dolist (check checks)
          (insert (format "- %s: %s\n" (upcase (symbol-name (car check))) (cdr check)))))
      (special-mode)
      (display-buffer (current-buffer)))))

;;;; The minor mode

(defvar vulcan-command-map
  (let ((map (make-sparse-keymap)))
    (define-key map "n" #'vulcan-notes)
    (define-key map "s" #'vulcan-search)
    (define-key map "t" #'vulcan-tags)
    (define-key map "b" #'vulcan-backlinks)
    (define-key map "d" #'vulcan-daily)
    (define-key map "w" #'vulcan-weekly)
    (define-key map "m" #'vulcan-monthly)
    (define-key map "i" #'vulcan-insert-template)
    (define-key map "x" #'vulcan-toggle-task)
    (define-key map "c" #'vulcan-capture)
    (define-key map "M" #'vulcan-move)
    (define-key map "e" #'vulcan-extract)
    (define-key map "S" #'vulcan-scan)
    (define-key map "r" #'vulcan-render-toggle)
    (define-key map "D" #'vulcan-doctor)
    (define-key map "?" #'vulcan-status)
    (define-key map "h" #'vulcan-health)
    map)
  "Vulcan commands, under `vulcan-keymap-prefix' in vault notes.")

(defvar vulcan-mode-map
  (let ((map (make-sparse-keymap)))
    (when vulcan-keymap-prefix
      (define-key map (kbd vulcan-keymap-prefix) vulcan-command-map))
    map)
  "Keymap of `vulcan-mode'.")

(define-minor-mode vulcan-mode
  "Vulcan features in a note the Vulcan server manages.
Draws query results and the backlink count, and binds
`vulcan-command-map' under `vulcan-keymap-prefix'."
  :lighter (:eval (if vulcan-live-state (format " Vulcan[%s]" vulcan-live-state) " Vulcan"))
  :keymap vulcan-mode-map
  (if vulcan-mode
      (progn
        (add-hook 'after-save-hook #'vulcan-render-refresh nil t)
        (add-hook 'after-change-functions #'vulcan--schedule-refresh nil t)
        (vulcan-render-refresh))
    (remove-hook 'after-save-hook #'vulcan-render-refresh t)
    (remove-hook 'after-change-functions #'vulcan--schedule-refresh t)
    (when (timerp vulcan--render-timer)
      (cancel-timer vulcan--render-timer))
    (vulcan--clear 'render)
    (vulcan--clear 'lens)))

(defun vulcan--managed-hook ()
  "Turn `vulcan-mode' on or off as Eglot starts or stops managing a buffer."
  (if (and (bound-and-true-p eglot--managed-mode) (vulcan--server))
      (vulcan-mode 1)
    (when (bound-and-true-p vulcan-mode)
      (vulcan-mode -1))))

(defun vulcan--maybe-start ()
  "Start the server for a note inside a vault (`vulcan-auto-start')."
  (when (and vulcan-auto-start buffer-file-name (vulcan--note-mode-p) (vulcan-vault-root))
    (eglot-ensure)))

;;;###autoload
(defun vulcan-setup ()
  "Register `vulcan lsp' with Eglot for notes inside vaults.
Notes in `vulcan-major-modes' inside a vault start the server when
visited (unless `vulcan-auto-start' is nil); elsewhere the next
`eglot-server-programs' entry for Markdown still applies."
  (interactive)
  (add-hook 'project-find-functions #'vulcan--project-find)
  (setq eglot-server-programs
        (seq-remove (lambda (entry) (eq (cdr entry) #'vulcan--contact)) eglot-server-programs))
  (setq vulcan--eglot-entry
        (cons (mapcar (lambda (mode) (list mode :language-id "markdown")) vulcan-major-modes)
              #'vulcan--contact))
  (push vulcan--eglot-entry eglot-server-programs)
  (add-hook 'eglot-managed-mode-hook #'vulcan--managed-hook)
  (add-hook 'find-file-hook #'vulcan--maybe-start))

(provide 'vulcan)
;;; vulcan.el ends here
