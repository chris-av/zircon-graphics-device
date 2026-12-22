# Helpers that run R and a fake viewer as separate processes, so each test
# gets a fresh session and a private socket directory.

fake_viewer_bin <- function() {
  p <- Sys.getenv("RPLOT_FAKE_VIEWER")
  if (!nzchar(p)) {
    # From the source tree: <repo>/r-package/tests/testthat -> <repo>/target
    p <- file.path(testthat::test_path(), "..", "..", "..", "target", "debug", "examples", "fake_viewer")
  }
  if (!file.exists(p)) testthat::skip("fake_viewer not built (cargo build -p rplot-protocol --example fake_viewer)")
  normalizePath(p)
}

new_runtime_dir <- function() {
  d <- tempfile("rplot-rt-")
  dir.create(d, mode = "0700")
  Sys.chmod(d, "0700")
  d
}

# Starts the fake viewer; returns its pid. Waits until it is listening.
start_fake_viewer <- function(runtime_dir, log, args = character()) {
  pidfile <- tempfile()
  cmd <- sprintf("echo $$ > %s; exec env XDG_RUNTIME_DIR=%s %s %s %s",
                 shQuote(pidfile), shQuote(runtime_dir), shQuote(fake_viewer_bin()),
                 shQuote(log), paste(shQuote(args), collapse = " "))
  system2("sh", c("-c", shQuote(cmd)), wait = FALSE, stdout = FALSE, stderr = FALSE)
  for (i in 1:100) {
    if (file.exists(log) && any(readLines(log, warn = FALSE) == "Listening")) break
    Sys.sleep(0.05)
  }
  as.integer(readLines(pidfile, warn = FALSE)[1])
}

stop_process <- function(pid) {
  if (!is.na(pid)) tools::pskill(pid)
  invisible()
}

fake_log <- function(log) {
  if (!file.exists(log)) return(character())
  l <- readLines(log, warn = FALSE)
  l[l != "Listening"]  # not setdiff(): that would also drop repeated lines
}

# Runs `code` in a fresh R. interactive = TRUE runs it as a console session.
run_r <- function(code, runtime_dir, interactive = TRUE, env = character()) {
  script <- tempfile(fileext = ".R")
  writeLines(code, script)
  base_env <- c(
    paste0("XDG_RUNTIME_DIR=", runtime_dir),
    "WAYLAND_DISPLAY=",   # never start a real viewer from tests
    "DISPLAY=",           # so the fallback device is pdf()
    "RPLOT_VIEWER=",
    paste0("R_LIBS=", paste(.libPaths(), collapse = ":"))
  )
  r <- file.path(R.home("bin"), "R")
  args <- c("--no-save", "--no-restore", "--quiet", "--no-init-file")
  if (interactive) {
    out <- suppressWarnings(system2(r, c("--interactive", args), stdin = script,
                                    stdout = TRUE, stderr = TRUE, env = c(base_env, env)))
  } else {
    out <- suppressWarnings(system2(file.path(R.home("bin"), "Rscript"), c("--no-init-file", script),
                                    stdout = TRUE, stderr = TRUE, env = c(base_env, env)))
  }
  out
}
