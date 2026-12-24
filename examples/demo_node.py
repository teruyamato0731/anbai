"""A parameter-only ROS 2 node for trying anbai; no hardware or actuators."""
import rclpy
from rclpy.node import Node


def main():
    rclpy.init()
    node = Node("controller", namespace="/anbai_demo")
    node.declare_parameter("gain", 1.25)
    node.declare_parameter("enabled", False)
    node.declare_parameter("label", "node")
    node.declare_parameter("retry_count", 3)
    print("ANBAI_DEMO_READY /anbai_demo/controller", flush=True)
    try:
        rclpy.spin(node)
    except KeyboardInterrupt:
        pass
    finally:
        node.destroy_node()
        if rclpy.ok():
            rclpy.shutdown()


if __name__ == "__main__":
    main()
