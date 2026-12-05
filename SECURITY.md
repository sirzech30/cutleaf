# Security Policy

## Scope

Cutleaf processes untrusted PDF files locally using `lopdf`, `poppler-glib`, `cairo`, and `image`. Because PDF parsing and FFI rendering handle complex binary inputs, security reports involving parser panics, memory safety issues in FFI bindings, redaction bypasses, or unintended data leakage are especially important.

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Instead:
1. Use GitHub's **Private Vulnerability Reporting** feature on the repository's Security tab (if enabled), or
2. Contact the maintainers privately with:
   - A clear description of the vulnerability and affected component
   - Steps or a minimal PDF sample to reproduce the issue
   - Any suggested mitigation or patch, if available

We will acknowledge receipt, investigate, and coordinate a fix before public disclosure.
