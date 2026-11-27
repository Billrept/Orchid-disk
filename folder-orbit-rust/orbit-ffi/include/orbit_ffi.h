// C interface to the OrchidDisk Rust engine (orbit-ffi). Hand-written to
// match orbit-ffi/src/lib.rs; the Rust tests and the Swift probe both call it.
//
// Threading: use one OrbitApp from one thread (the Swift main thread).
// Ownership: char* results are released with orbit_string_free.
// Identity: items are index paths (uint64 arrays from the scan root). Every
// call that acts on an item takes the result_id of the scan the caller saw;
// a different current result returns ORBIT_ERR_STALE_RESULT and does nothing.

#ifndef ORBIT_FFI_H
#define ORBIT_FFI_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct OrbitApp OrbitApp;

enum {
    ORBIT_OK = 0,
    ORBIT_ERR_BUSY = 1,
    ORBIT_ERR_NOTHING_SELECTED = 2,
    ORBIT_ERR_VOLUME_GONE = 3,
    ORBIT_ERR_BLOCKED = 4,
    ORBIT_ERR_BAD_ARGUMENT = 5,
    ORBIT_ERR_STALE_RESULT = -1,
    ORBIT_ERR_STALE_PATH = -2,
    ORBIT_ERR_NOT_APPLICABLE = -3,
    ORBIT_ERR_MISSING_PATH = -4,
};

enum {
    ORBIT_STATUS_IDLE = 0,
    ORBIT_STATUS_SCANNING = 1,
    ORBIT_STATUS_FINISHED = 2,
    ORBIT_STATUS_FAILED = 3,
    ORBIT_STATUS_CANCELLED = 4,
    ORBIT_STATUS_INVALIDATED = 5,
};

enum {
    ORBIT_ACTION_EXPAND = 0,
    ORBIT_ACTION_PREVIEW = 1,
    ORBIT_ACTION_SHOW_IN_FINDER = 2,
    ORBIT_ACTION_OPEN_IN_TERMINAL = 3,
    ORBIT_ACTION_MOVE_TO_COLLECTOR = 4,
};

enum {
    ORBIT_METRIC_DISK_USAGE = 0,  // allocated bytes (st_blocks x 512), the default
    ORBIT_METRIC_LOGICAL_SIZE = 1, // file lengths
};

enum {
    ORBIT_NAV_UP = 0,
    ORBIT_NAV_DOWN = 1,
    ORBIT_NAV_DRILL_IN = 2,
    ORBIT_NAV_DRILL_OUT = 3,
};

#define ORBIT_NO_BRANCH 0xFFFFFFFFu

typedef struct {
    uint64_t capacity;
    uint64_t available;
    uint8_t has_capacity;
    uint8_t has_available;
    uint8_t read_only;
    uint8_t kind; // 0 startup, 1 internal, 2 external, 3 disk image, 4 other
    uint8_t selected;
    uint8_t can_scan;
    uint8_t scans_data_volume;
} OrbitVolume;

typedef struct {
    uint32_t status;
    uint64_t scan_id;
    uint64_t result_id; // changes with a new report and with a metric switch
    uint32_t metric;    // ORBIT_METRIC_* of the report's sizes
    uint8_t has_progress;
    uint8_t complete;
    uint64_t entries_visited;
    uint64_t bytes_counted;
    uint64_t logical_bytes;   // file lengths, every hard link counted
    uint64_t allocated_bytes; // st_blocks x 512, hard links once; not reclaimable
    uint64_t presented_bytes; // the total in the report's metric
    uint64_t regular_files;
    uint64_t directories;
    uint64_t policy_skips;
    uint64_t unreadable;
    uint8_t has_report;
    uint8_t screen; // 0 Disks & Folders, 1 report
    uint8_t can_back;
    uint8_t can_forward;
} OrbitState;

typedef struct {
    uint8_t available;
    uint64_t drill_len;
    uint64_t ranked_len;
    int64_t cursor;
    uint64_t drill_size;
    uint8_t has_selection;
} OrbitChart;

typedef struct {
    uint64_t size;
    double fraction;
    uint64_t child_index;
    uint8_t is_dir;
    uint8_t incomplete;
    uint8_t selected;
} OrbitRow;

typedef struct {
    double start;
    double end;
    uint32_t depth;
    uint32_t branch;
    uint64_t size;
    uint8_t is_dir;
    uint8_t incomplete;
    uint8_t selected;
} OrbitSegment;

typedef struct {
    uint8_t available;
    uint64_t unreadable;
    uint64_t symlinks;
    uint64_t other_filesystems;
    uint64_t special_files;
    uint64_t unreadable_listed;
    uint64_t skipped_listed;
    uint8_t unreadable_truncated;
    uint8_t skipped_truncated;
    uint8_t incomplete;
} OrbitIssues;

OrbitApp *orbit_app_new(void);
void orbit_app_free(OrbitApp *app);
void orbit_string_free(char *text);
char *orbit_version(void);
char *orbit_size_explanation(uint32_t metric);
char *orbit_size_metric_name(uint32_t metric);
uint32_t orbit_size_metric(OrbitApp *app);
int32_t orbit_set_size_metric(OrbitApp *app, uint32_t metric);
char *orbit_format_bytes(uint64_t bytes);
float orbit_ring_width(float max_r, uint32_t max_depth);

void orbit_refresh(OrbitApp *app);
uint64_t orbit_volume_count(OrbitApp *app);
int32_t orbit_volume_info(OrbitApp *app, uint64_t index, OrbitVolume *out);
char *orbit_volume_name(OrbitApp *app, uint64_t index);
char *orbit_volume_detail(OrbitApp *app, uint64_t index);
char *orbit_volume_block_reason(OrbitApp *app, uint64_t index);
void orbit_select_volume(OrbitApp *app, uint64_t index);

int32_t orbit_scan_selected(OrbitApp *app, uint64_t *scan_id_out);
int32_t orbit_scan_folder(OrbitApp *app, const uint8_t *path, size_t len, uint64_t *scan_id_out);
uint8_t orbit_can_choose_folder(OrbitApp *app);
int32_t orbit_can_scan(OrbitApp *app);
void orbit_cancel(OrbitApp *app);
int32_t orbit_poll(OrbitApp *app, OrbitState *out);
char *orbit_target_label(OrbitApp *app);
char *orbit_failure_message(OrbitApp *app);

int32_t orbit_chart_info(OrbitApp *app, OrbitChart *out);
int64_t orbit_drill_path(OrbitApp *app, uint64_t *out, size_t cap);
uint64_t orbit_crumbs_build(OrbitApp *app);
int32_t orbit_crumb_info(OrbitApp *app, uint64_t index); // 0 context, 1 scan root, 2 folder
char *orbit_crumb_label(OrbitApp *app, uint64_t index);
int32_t orbit_crumb_go(OrbitApp *app, uint64_t index);

void orbit_go_back(OrbitApp *app);
void orbit_go_forward(OrbitApp *app);
void orbit_show_picker(OrbitApp *app);
int32_t orbit_show_report(OrbitApp *app);
char *orbit_display_path(OrbitApp *app, const uint8_t *path, size_t len);
char *orbit_report_label(OrbitApp *app);
int32_t orbit_row_info(OrbitApp *app, uint64_t index, OrbitRow *out);
char *orbit_row_name(OrbitApp *app, uint64_t index);
uint64_t orbit_layout_build(OrbitApp *app, double fit_radius);
double orbit_min_arc_px(void);
double orbit_layout_ring_width(OrbitApp *app);
uint32_t orbit_layout_max_depth(OrbitApp *app);
int32_t orbit_segment_info(OrbitApp *app, uint64_t index, OrbitSegment *out);
int64_t orbit_hit_test(OrbitApp *app, double x, double y, uint64_t *out, size_t cap);
int32_t orbit_viewport(OrbitApp *app, double *out); // scale, tx, ty
void orbit_zoom_about(OrbitApp *app, double x, double y, double factor);
void orbit_pan(OrbitApp *app, double dx, double dy);
void orbit_reset_zoom(OrbitApp *app);

int32_t orbit_issues_build(OrbitApp *app, OrbitIssues *out);
int32_t orbit_issue_info(OrbitApp *app, uint64_t index); // 0 unreadable, 1 symlink, 2 other fs, 3 special
char *orbit_issue_reason(OrbitApp *app, uint64_t index);
int64_t orbit_issue_path(OrbitApp *app, uint64_t index, uint8_t *out, size_t cap);
int64_t orbit_selected_path(OrbitApp *app, uint64_t *out, size_t cap);
int32_t orbit_select_path(OrbitApp *app, uint64_t result_id, const uint64_t *path, size_t len);
int32_t orbit_drill_to(OrbitApp *app, uint64_t result_id, const uint64_t *path, size_t len);
int32_t orbit_navigate(OrbitApp *app, uint32_t action);

int32_t orbit_actions_for(OrbitApp *app, uint64_t result_id, const uint64_t *path, size_t len, uint32_t *out, size_t cap);
char *orbit_action_label(uint32_t action);
uint8_t orbit_action_enabled(uint32_t action);
int64_t orbit_item_path(OrbitApp *app, uint64_t result_id, const uint64_t *path, size_t len, uint8_t *out, size_t cap);
int64_t orbit_terminal_path(OrbitApp *app, uint64_t result_id, const uint64_t *path, size_t len, uint8_t *out, size_t cap);
int32_t orbit_item_exists(OrbitApp *app, uint64_t result_id, const uint64_t *path, size_t len);

#ifdef __cplusplus
}
#endif

#endif
