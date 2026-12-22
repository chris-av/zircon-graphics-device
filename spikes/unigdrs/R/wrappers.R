spike_revision <- function() .Call("wrap__spike_revision", PACKAGE = "unigdrs")
# Attach the Rust client to device `devnum`. Background renders at w x h go to out_dir.
spike_attach <- function(devnum, out_dir, w, h) .Call("wrap__spike_attach", as.integer(devnum), out_dir, as.double(w), as.double(h), PACKAGE = "unigdrs")
# Ask the background thread to render the newest plot at w x h, waiting at most wait_ms.
spike_request <- function(w, h, wait_ms) .Call("wrap__spike_request", as.double(w), as.double(h), as.integer(wait_ms), PACKAGE = "unigdrs")
# Render the newest plot on the main thread; returns the SVG text.
spike_render_main <- function(w, h) .Call("wrap__spike_render_main", as.double(w), as.double(h), PACKAGE = "unigdrs")
