// Independent reference-data generator; never linked into ballance-core.
// Run against doyaGu/ivp c13d9697c7d7b7800c3c1e9bcb7057d2e53c8bd2.
#include <ivp_physics.hxx>
#include <ivp_templates.hxx>
#include <ivp_material.hxx>
#include <ivp_time.hxx>
#include <ivu_x87.hxx>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <unistd.h>

struct Counter : IVP_Listener_PSI {
    unsigned long long count = 0;
    void event_PSI(IVP_Event_PSI *) { ++count; }
    void environment_will_be_deleted(IVP_Environment *) {}
};

static unsigned bits(float value) {
    unsigned result;
    std::memcpy(&result, &value, 4);
    return result;
}
static unsigned long long bits64(double value) {
    unsigned long long result;
    std::memcpy(&result, &value, 8);
    return result;
}
static void vector(const float *v) {
    std::printf("[%u,%u,%u]", bits(v[0]), bits(v[1]), bits(v[2]));
}
static void position(IVP_Environment *env, IVP_Core *core, float *result) {
    IVP_U_Matrix matrix;
    core->calc_at_matrix(env->get_current_time(), &matrix);
    for (int axis = 0; axis < 3; ++axis)
        result[axis] = static_cast<float>(matrix.vv.k[axis]);
}

static void run_case(int scenario) {
    const char *names[] = {"cold264", "warm132", "variable", "psi-boundary", "tiny-delta"};
    const int lengths[] = {264, 132, 160, 96, 16};
    const float variable[] = {0, 0.0001f, 4, 13, 41, 0, 9.5f, 1000.0f/264.0f};
    const float tiny[] = {0, 0.0001f, 0.001f, 0.01f};
    const float boundary = std::nextafter(15.625f, 0.0f);
    const double step = scenario == 3 ? 0.015625 : 1.0/66.0;
    float average = scenario == 1 ? 1000.0f/132.0f : scenario == 3 ? boundary : 0;
    const float seed = average;
    const float gravity[3] = {scenario == 2 ? 0.125f : 0,
                              scenario == 3 ? 0 : -9.81f,
                              scenario == 2 ? 0.375f : 0};
    const float velocity[3] = {2, scenario == 2 ? 3.0f : 0, scenario == 2 ? -1.0f : 0};
    const double initial_position[3] = {0.25, 5, 0.125};

    IVP_X87_Control control = {IVP_X87_Arithmetic::PRECISION_64, IVP_X87_Arithmetic::ROUND_NEAREST};
    IVP_X87_Control::set(control);
    IVP_Application_Environment application;
    IVP_Environment *env = IVP_Environment_Manager::get_environment_manager()
        ->create_environment(&application, "ballance-core-free-flight-reference", 0);
    env->set_delta_PSI_time(step);
    IVP_U_Point g(gravity[0], gravity[1], gravity[2]);
    env->set_gravity(&g);
    Counter counter;
    env->add_listener_PSI(&counter);

    IVP_Material_Simple material(0.8, 0.0);
    IVP_Template_Real_Object object;
    object.mass = 1;
    object.material = &material;
    object.physical_unmoveable = IVP_FALSE;
    object.pinned = IVP_FALSE;
    object.enable_piling_optimization = IVP_FALSE;
    object.speed_damp_factor = 0;
    object.rot_speed_damp_factor.set(0,0,0);
    IVP_Template_Ball ball_template;
    ball_template.radius = 0.5f;
    IVP_U_Quat rotation;
    rotation.init();
    IVP_U_Point origin(initial_position[0],initial_position[1],initial_position[2]);
    IVP_Ball *ball = env->create_ball(&ball_template,&object,&rotation,&origin);
    IVP_Core *core = ball->get_core();
    ball->ensure_in_simulation_now();
    core->speed.set(velocity[0],velocity[1],velocity[2]);
    core->rot_speed.set(0,0,0);

    if(scenario) std::printf(",");
    std::printf("{\"scene\":{\"name\":\"%s\",\"position\":[%.17g,%.17g,%.17g],"
                "\"velocity\":[%.9g,%.9g,%.9g],\"gravity\":[%.9g,%.9g,%.9g],"
                "\"psi_seconds\":%.17g,\"initial_average_delta\":%.9g},\"frames\":[",
                names[scenario],initial_position[0],initial_position[1],initial_position[2],
                velocity[0],velocity[1],velocity[2],gravity[0],gravity[1],gravity[2],step,seed);
    for(int frame=0;frame<lengths[scenario];++frame) {
        float delta = scenario==0 ? 1000.0f/264.0f : scenario==1 ? 1000.0f/132.0f :
                      scenario==2 ? variable[frame%8] : scenario==3 ? boundary : tiny[frame%4];
        float before[3], before_velocity[3], after[3];
        position(env,core,before);
        for(int axis=0;axis<3;++axis) before_velocity[axis]=core->speed.k[axis];
        // CKIpionManager::SetDeltaTime, physics_RT 81fe77d, scalar host boundary.
        const double smoothed = (average*3.0+delta)*0.25;
        average=static_cast<float>(smoothed);
        const float physics_delta=static_cast<float>(smoothed*0.001f);
        // The reference engine occasionally prints statistics to stdout.
        // Keep those diagnostics off the JSON stream without changing IVP.
        std::fflush(stdout);
        const int saved_stdout = dup(STDOUT_FILENO);
        dup2(STDERR_FILENO, STDOUT_FILENO);
        env->simulate_dtime(physics_delta);
        std::fflush(stdout);
        dup2(saved_stdout, STDOUT_FILENO);
        close(saved_stdout);
        position(env,core,after);
        if(frame) std::printf(",");
        std::printf("{\"delta_bits\":%u,\"pre_position_bits\":",bits(delta)); vector(before);
        std::printf(",\"pre_velocity_bits\":"); vector(before_velocity);
        std::printf(",\"position_bits\":"); vector(after);
        std::printf(",\"velocity_bits\":"); vector(core->speed.k);
        std::printf(",\"physics_time_bits\":%llu,\"last_psi_bits\":%llu,\"psi_steps\":%llu,"
                    "\"average_bits\":%u,\"physics_delta_bits\":%u}",
                    bits64(env->get_current_time().get_time()),bits64(env->get_old_time_of_last_PSI().get_time()),
                    counter.count,bits(average),bits(physics_delta));
    }
    std::printf("]}");
    env->remove_listener_PSI(&counter);
    delete env;
    IVP_X87_Control::reset();
}
int main() {
    std::printf("{\"ivp_commit\":\"c13d9697c7d7b7800c3c1e9bcb7057d2e53c8bd2\",\"x87_emulation\":true,\"cases\":[");
    for(int scenario=0;scenario<5;++scenario) run_case(scenario);
    std::printf("]}\n");
}
