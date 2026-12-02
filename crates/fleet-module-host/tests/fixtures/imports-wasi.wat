;; A component importing a WASI interface, which the host does not
;; provide (ADR 0183 §2): loading it must fail naming the import.
(component
  (import "wasi:cli/environment@0.2.0" (instance
    (export "initial-cwd" (func (result (option string))))
  ))
)
