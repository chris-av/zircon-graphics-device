#' A native plot window for R on Wayland
#'
#' Opens a graphics device whose plots appear in the `rplot-viewer` window.
#' Use it as R's default device by adding this to `~/.Rprofile`:
#'
#' ```r
#' if (interactive() && requireNamespace("rplot", quietly = TRUE)) {
#'   options(device = rplot::rplot)
#' }
#' ```
#'
#' Loading the package changes nothing; only that line (or calling `rplot()`)
#' turns it on. In non-interactive R (`Rscript`, knitr, Quarto), or when no
#' Wayland display or viewer is available, `rplot()` opens the device R would
#' otherwise have used, after one warning.
#'
#' @param width,height Size of the plot in pixels (1/72 inch). By default,
#'   the size of the viewer window.
#' @param bg Background colour.
#' @param pointsize Default text size in points.
#' @param ... Passed to the fallback device when rplot can't be used.
#' @return The device number, invisibly.
#' @export
rplot <- function(width = NULL, height = NULL, bg = "white", pointsize = 12, ...) {
  if (!interactive() || isTRUE(getOption("knitr.in.progress"))) {
    return(invisible(open_fallback(...)))
  }
  fallback <- function(reason) {
    warn_once(paste0("rplot: ", reason, " Using the default graphics device instead."))
    invisible(open_fallback(...))
  }
  if (!requireNamespace("unigd", quietly = TRUE)) {
    return(fallback("the unigd package is not installed."))
  }
  err <- rplot_check_api_()
  if (nzchar(err)) return(fallback(err))

  label <- sprintf("R %s (pid %d)", getRversion(), Sys.getpid())
  res <- rplot_connect_(find_viewer(), label)
  if (res[1] != "ok") return(fallback(res[2]))

  w <- if (is.null(width)) as.numeric(res[3]) else width
  h <- if (is.null(height)) as.numeric(res[4]) else height
  attached <- FALSE
  on.exit(if (!attached) rplot_cancel_(), add = TRUE)

  unigd::ugd(width = w, height = h, bg = bg, pointsize = pointsize)
  dev <- grDevices::dev.cur()
  msg <- rplot_attach_(dev)
  if (nzchar(msg)) {
    grDevices::dev.off(dev)
    return(fallback(msg))
  }
  attached <- TRUE
  invisible(dev)
}

#' Status of rplot devices
#'
#' @return A data frame with one row per open rplot device.
#' @export
rplot_status <- function() {
  devs <- grDevices::dev.list()
  rows <- lapply(devs, function(d) {
    info <- rplot_info_(d)
    if (length(info) == 0) return(NULL)
    data.frame(device = d, connected = info[1] == "true", session = info[2],
               viewer = info[3], stringsAsFactors = FALSE)
  })
  rows <- Filter(Negate(is.null), rows)
  if (length(rows) == 0) {
    return(data.frame(device = integer(), connected = logical(), session = character(),
                      viewer = character(), stringsAsFactors = FALSE))
  }
  do.call(rbind, rows)
}

# The device R would have used without rplot. options(rplot.fallback) can
# name another device function.
open_fallback <- function(...) {
  dev <- getOption("rplot.fallback")
  if (is.null(dev)) {
    x11_ok <- interactive() && nzchar(Sys.getenv("DISPLAY")) &&
      isTRUE(capabilities("X11"))
    dev <- if (x11_ok) grDevices::X11 else grDevices::pdf
  }
  dev(...)
  invisible(grDevices::dev.cur())
}

# Path of the rplot-viewer program, or "" if not found.
find_viewer <- function() {
  candidates <- c(
    getOption("rplot.viewer", ""),
    Sys.getenv("RPLOT_VIEWER"),
    Sys.which("rplot-viewer"),
    system.file("bin", "rplot-viewer", package = "rplot")
  )
  for (p in candidates) {
    if (nzchar(p) && file.exists(p) && file.access(p, 1) == 0) {
      return(normalizePath(p))
    }
  }
  ""
}

the <- new.env(parent = emptyenv())
the$warned <- character()

warn_once <- function(msg) {
  if (!msg %in% the$warned) {
    the$warned <- c(the$warned, msg)
    warning(msg, call. = FALSE)
  }
}
