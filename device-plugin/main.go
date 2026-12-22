// ohm-device-plugin offers a chip's devices to Kubernetes: each device node
// of the node that matches --devices is one of --resource, and a container
// that asks for some gets their nodes.
//
// It runs as a DaemonSet, with the node's /dev at /host/dev and the
// kubelet's device plugin directory. ohm marks its devices unhealthy while
// it swaps the chip or its driver, through the HTTP server on --control:
// POST /unhealthy, then POST /healthy once the chip is back, which answers
// how many devices there are. A device unhealthy is one the kubelet admits
// no pod to, so a pod started during a swap waits for it rather than
// failing.
package main

import (
	"context"
	"flag"
	"fmt"
	"log"
	"net"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/credentials/insecure"
	pluginapi "k8s.io/kubelet/pkg/apis/deviceplugin/v1beta1"
)

// The node's /dev, as the container sees it.
const hostDev = "/host/dev"

// How often the device nodes, and the plugin's socket, are looked at.
const poll = time.Second

func main() {
	resource := flag.String("resource", "", "the resource the devices are, as tensor0.dev/matmul")
	devices := flag.String("devices", "", "the device nodes, a pattern of the node's: /dev/tensor[0-9]*")
	control := flag.String("control", "/run/ohm-device-plugin/control.sock", "the control socket")
	flag.Parse()
	if *resource == "" || !strings.HasPrefix(*devices, "/dev/") {
		log.Fatal("--resource and --devices, a pattern under /dev/, are needed")
	}
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGTERM, syscall.SIGINT)
	defer stop()
	p := &plugin{resource: *resource, pattern: *devices, healthy: true, changed: make(chan struct{})}
	p.scan()
	go p.watch(ctx)
	go p.control(*control)
	if err := p.serve(ctx); err != nil {
		log.Fatal(err)
	}
}

type plugin struct {
	pluginapi.UnimplementedDevicePluginServer
	resource string
	pattern  string

	mu sync.Mutex
	// Each device's node, by its ID, its path under /dev.
	nodes   []string
	healthy bool
	// Closed, and replaced, when the devices or their health change.
	changed chan struct{}
}

// scan looks for the devices again, and says whether they changed.
func (p *plugin) scan() bool {
	matches, _ := filepath.Glob(filepath.Join(hostDev, strings.TrimPrefix(p.pattern, "/dev/")))
	nodes := make([]string, 0, len(matches))
	for _, m := range matches {
		nodes = append(nodes, strings.TrimPrefix(m, hostDev+"/"))
	}
	slices.Sort(nodes)
	p.mu.Lock()
	defer p.mu.Unlock()
	if slices.Equal(nodes, p.nodes) {
		return false
	}
	p.nodes = nodes
	p.notify()
	return true
}

// notify wakes each ListAndWatch. p.mu is held.
func (p *plugin) notify() {
	close(p.changed)
	p.changed = make(chan struct{})
}

// setHealthy marks every device healthy or not, and answers how many there
// are.
func (p *plugin) setHealthy(healthy bool) int {
	p.scan()
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.healthy != healthy {
		p.healthy = healthy
		p.notify()
	}
	return len(p.nodes)
}

// watch scans for the devices until ctx ends.
func (p *plugin) watch(ctx context.Context) {
	for {
		select {
		case <-ctx.Done():
			return
		case <-time.After(poll):
			if p.scan() {
				log.Printf("devices: %v", p.list())
			}
		}
	}
}

func (p *plugin) list() []string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return slices.Clone(p.nodes)
}

// control serves ohm's requests on the Unix socket at path.
func (p *plugin) control(path string) {
	os.Remove(path)
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		log.Fatal(err)
	}
	listener, err := net.Listen("unix", path)
	if err != nil {
		log.Fatal(err)
	}
	mux := http.NewServeMux()
	health := func(healthy bool) http.HandlerFunc {
		return func(w http.ResponseWriter, _ *http.Request) {
			n := p.setHealthy(healthy)
			log.Printf("healthy %v: %d devices", healthy, n)
			fmt.Fprintln(w, n)
		}
	}
	mux.HandleFunc("POST /healthy", health(true))
	mux.HandleFunc("POST /unhealthy", health(false))
	log.Fatal(http.Serve(listener, mux))
}

// serve serves the kubelet and registers with it, and again each time the
// kubelet starts again, which removes the plugins' sockets; until ctx ends.
func (p *plugin) serve(ctx context.Context) error {
	name := "ohm-" + strings.NewReplacer("/", "-", ".", "-").Replace(p.resource) + ".sock"
	socket := filepath.Join(pluginapi.DevicePluginPath, name)
	for {
		os.Remove(socket)
		listener, err := net.Listen("unix", socket)
		if err != nil {
			return err
		}
		server := grpc.NewServer()
		pluginapi.RegisterDevicePluginServer(server, p)
		go server.Serve(listener)
		for err := p.register(ctx, name); err != nil; err = p.register(ctx, name) {
			log.Printf("registering: %v", err)
			select {
			case <-ctx.Done():
				server.Stop()
				return nil
			case <-time.After(poll):
			}
		}
		log.Printf("registered %s: %v", p.resource, p.list())
		for alive := true; alive; {
			select {
			case <-ctx.Done():
				server.Stop()
				return nil
			case <-time.After(poll):
				_, err := os.Stat(socket)
				alive = err == nil
			}
		}
		server.Stop()
	}
}

// register registers the plugin, its socket name, with the kubelet.
func (p *plugin) register(ctx context.Context, name string) error {
	conn, err := grpc.NewClient("unix://"+pluginapi.KubeletSocket,
		grpc.WithTransportCredentials(insecure.NewCredentials()))
	if err != nil {
		return err
	}
	defer conn.Close()
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	_, err = pluginapi.NewRegistrationClient(conn).Register(ctx, &pluginapi.RegisterRequest{
		Version:      pluginapi.Version,
		Endpoint:     name,
		ResourceName: p.resource,
	})
	return err
}

func (p *plugin) GetDevicePluginOptions(context.Context, *pluginapi.Empty) (*pluginapi.DevicePluginOptions, error) {
	return &pluginapi.DevicePluginOptions{}, nil
}

// ListAndWatch sends the devices, and again each time they or their health
// change.
func (p *plugin) ListAndWatch(_ *pluginapi.Empty, stream pluginapi.DevicePlugin_ListAndWatchServer) error {
	for {
		p.mu.Lock()
		health := pluginapi.Healthy
		if !p.healthy {
			health = pluginapi.Unhealthy
		}
		devices := make([]*pluginapi.Device, 0, len(p.nodes))
		for _, node := range p.nodes {
			devices = append(devices, &pluginapi.Device{ID: id(node), Health: health})
		}
		changed := p.changed
		p.mu.Unlock()
		if err := stream.Send(&pluginapi.ListAndWatchResponse{Devices: devices}); err != nil {
			return err
		}
		select {
		case <-stream.Context().Done():
			return nil
		case <-changed:
		}
	}
}

// Allocate gives each container the nodes of the devices it was given.
func (p *plugin) Allocate(_ context.Context, request *pluginapi.AllocateRequest) (*pluginapi.AllocateResponse, error) {
	response := &pluginapi.AllocateResponse{}
	for _, r := range request.ContainerRequests {
		container := &pluginapi.ContainerAllocateResponse{}
		for _, device := range r.DevicesIds {
			path := "/dev/" + node(device)
			container.Devices = append(container.Devices, &pluginapi.DeviceSpec{
				ContainerPath: path,
				HostPath:      path,
				Permissions:   "rw",
			})
		}
		response.ContainerResponses = append(response.ContainerResponses, container)
	}
	return response, nil
}

func (p *plugin) PreStartContainer(context.Context, *pluginapi.PreStartContainerRequest) (*pluginapi.PreStartContainerResponse, error) {
	return &pluginapi.PreStartContainerResponse{}, nil
}

// id is the device ID of the node at /dev/node: its path, with each / a :.
func id(node string) string { return strings.ReplaceAll(node, "/", ":") }

// node is the node, under /dev, of device ID id.
func node(id string) string { return strings.ReplaceAll(id, ":", "/") }
