// Declarations shared by main.c and mcp_server.cpp in the public X16 fork
// at a5ddb806. The server implementation lives entirely in the fork.
#ifndef CC8B_X16_MCP_SERVER_H
#define CC8B_X16_MCP_SERVER_H

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    bool initialized;
    bool running;
    struct {
        int port;
        bool enabled;
        bool debug_mode;
    } config;
    void *server_thread;
} mcp_server_state_t;

bool mcp_server_init(int port, bool debug_mode);
bool mcp_server_start(void);
void mcp_server_stop(void);
void mcp_server_cleanup(void);
bool mcp_server_is_running(void);
mcp_server_state_t *mcp_server_get_state(void);

#ifdef __cplusplus
}
#endif

#endif
