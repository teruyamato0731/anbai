"""A parameter-only ROS 2 node for trying anbai; no hardware or actuators."""
import rclpy
from rclpy.node import Node
from rclpy.executors import SingleThreadedExecutor


def main():
    rclpy.init()
    node = Node("controller", namespace="/anbai_demo")
    node.declare_parameter("gain", 1.25)
    node.declare_parameter("enabled", False)
    node.declare_parameter("label", "node")
    node.declare_parameter("retry_count", 3)
    node.declare_parameter(
        "calibration.velocity_feedforward.reference_description",
        "Velocity feedforward calibration measured across the full operating range; "
        "verify the final calibration checkpoint before applying new gains.",
    )
    node.declare_parameter("calibration.velocity_samples", list(range(1001, 1017)))
    drive = Node("drive", namespace="/anbai_demo")
    drive.declare_parameter("gain", 0.75)
    drive.declare_parameter("wheel_radius", 0.08)
    sensors = Node("sensors", namespace="/anbai_demo")
    sensors.declare_parameter("gain", 1.5)
    sensors.declare_parameter("scan_rate", 8.0)
    executor = SingleThreadedExecutor()
    executor.add_node(node)
    executor.add_node(drive)
    executor.add_node(sensors)
    print("ANBAI_DEMO_READY /anbai_demo/controller", flush=True)
    try:
        executor.spin()
    except KeyboardInterrupt:
        pass
    finally:
        executor.shutdown()
        node.destroy_node()
        drive.destroy_node()
        sensors.destroy_node()
        if rclpy.ok():
            rclpy.shutdown()


if __name__ == "__main__":
    main()
