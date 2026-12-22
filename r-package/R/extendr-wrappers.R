# Thin wrappers around the Rust functions in src/rust/src/lib.rs.

rplot_check_api_ <- function() .Call("wrap__rplot_check_api_", PACKAGE = "rplot")

rplot_connect_ <- function(viewer, label) {
  .Call("wrap__rplot_connect_", as.character(viewer), as.character(label), PACKAGE = "rplot")
}

rplot_attach_ <- function(devnum) .Call("wrap__rplot_attach_", as.integer(devnum), PACKAGE = "rplot")

rplot_cancel_ <- function() invisible(.Call("wrap__rplot_cancel_", PACKAGE = "rplot"))

rplot_info_ <- function(devnum) .Call("wrap__rplot_info_", as.integer(devnum), PACKAGE = "rplot")
